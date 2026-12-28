use super::repo::{incident_in, Change};
use super::*;
use rusqlite::{params, OptionalExtension};

#[derive(Debug, Serialize)]
pub struct ReportFields {
    pub what_happened: String,
    pub impact: String,
    pub cause: String,
    pub follow_up: String,
}

impl ReportFields {
    pub(crate) fn public_text(&self) -> Self {
        Self {
            what_happened: plain_text::body(&self.what_happened).unwrap_or_default(),
            impact: plain_text::body(&self.impact).unwrap_or_default(),
            cause: plain_text::body(&self.cause).unwrap_or_default(),
            follow_up: plain_text::body(&self.follow_up).unwrap_or_default(),
        }
    }

    fn validate_publication(&self) -> Result<()> {
        let text = self.public_text();
        let errors = [
            ("what_happened", text.what_happened),
            ("impact", text.impact),
            ("follow_up", text.follow_up),
        ]
        .into_iter()
        .filter(|(_, value)| value.is_empty())
        .map(|(field, _)| FieldError {
            field,
            code: "required",
        })
        .collect::<Vec<_>>();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Error::Validation(errors))
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveReport {
    pub what_happened: String,
    pub impact: String,
    pub cause: String,
    pub follow_up: String,
    #[serde(default)]
    pub update_published: bool,
}

impl SaveReport {
    fn fields(self) -> Result<ReportFields> {
        let errors = [
            ("what_happened", &self.what_happened),
            ("impact", &self.impact),
            ("cause", &self.cause),
            ("follow_up", &self.follow_up),
        ]
        .into_iter()
        .filter_map(|(field, value)| {
            let code = if value.len() > 4000 {
                "too_long"
            } else if value
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
            {
                "invalid"
            } else {
                return None;
            };
            Some(FieldError { field, code })
        })
        .collect::<Vec<_>>();
        if !errors.is_empty() {
            return Err(Error::Validation(errors));
        }
        Ok(ReportFields {
            what_happened: self.what_happened.trim().to_owned(),
            impact: self.impact.trim().to_owned(),
            cause: self.cause.trim().to_owned(),
            follow_up: self.follow_up.trim().to_owned(),
        })
    }
}

#[derive(Debug, Serialize)]
pub enum ReportAction {
    Save(SaveReport),
    Publish,
    Withdraw,
}

#[derive(Debug, Serialize)]
pub struct IncidentReport {
    #[serde(flatten)]
    pub fields: ReportFields,
    pub published_at: Option<i64>,
    pub updated_at: i64,
}

#[derive(Serialize)]
pub struct ReportDetail {
    report: Option<IncidentReport>,
    duration_seconds: Option<i64>,
}

impl IncidentRepo {
    pub async fn incident_report(&self, scope: &OrgScope, authority: &Authority, id: i64) -> Result<ReportDetail> {
        let scope = *scope;
        let authority = authority.clone();
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let incident = incident_in(&scope, &tx, id)?;
                repo.authorize_page(&scope, &tx, &authority, incident.page_id)?;
                report_detail(&scope, &tx, &incident)
            })
            .await
    }

    pub(super) fn change_report(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        id: i64,
        action: ReportAction,
        now: i64,
    ) -> Result<Change> {
        let incident = incident_in(scope, tx, id)?;
        let resolved = incident.resolved_at.ok_or_else(|| invalid("status"))?;
        let current = report_detail(scope, tx, &incident)?.report;
        let published = current.as_ref().is_some_and(|report| report.published_at.is_some());
        let now = now
            .max(resolved)
            .max(current.as_ref().map_or(resolved, |report| report.updated_at));
        let refresh = match action {
            ReportAction::Save(input) => {
                if input.update_published != published {
                    return Err(invalid("published_at"));
                }
                let fields = input.fields()?;
                if published {
                    fields.validate_publication()?;
                }
                tx.execute(
                    "INSERT INTO incident_report (org_id, incident_id, what_happened, impact, cause, follow_up, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (org_id, incident_id) DO UPDATE SET what_happened = excluded.what_happened,
                      impact = excluded.impact, cause = excluded.cause, follow_up = excluded.follow_up,
                      updated_at = excluded.updated_at",
                    params![scope.org_id, id, fields.what_happened, fields.impact, fields.cause, fields.follow_up, now],
                )?;
                published
            }
            ReportAction::Publish | ReportAction::Withdraw => {
                let report = current.ok_or(Error::NotFound)?;
                let publish = matches!(action, ReportAction::Publish);
                if publish == published {
                    return Err(invalid("published_at"));
                }
                if publish {
                    self.require_published_page(scope, tx, incident.page_id)?;
                    report.fields.validate_publication()?;
                }
                tx.execute(
                    "UPDATE incident_report SET published_at = ?3, updated_at = ?4 WHERE org_id = ?1 AND incident_id = ?2",
                    params![scope.org_id, id, publish.then_some(now), now],
                )?;
                true
            }
        };
        Change::new(
            report_detail(scope, tx, &incident)?,
            id,
            refresh.then_some(incident.page_id),
        )
    }
}

fn report_detail(scope: &OrgScope, conn: &Connection, incident: &Incident) -> Result<ReportDetail> {
    let report = conn
        .query_row(
            "SELECT what_happened, impact, cause, follow_up, published_at, updated_at
             FROM incident_report WHERE org_id = ?1 AND incident_id = ?2",
            params![scope.org_id, incident.id],
            |row| {
                Ok(IncidentReport {
                    fields: ReportFields {
                        what_happened: row.get(0)?,
                        impact: row.get(1)?,
                        cause: row.get(2)?,
                        follow_up: row.get(3)?,
                    },
                    published_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(ReportDetail {
        report,
        duration_seconds: incident
            .resolved_at
            .map(|end| end.saturating_sub(incident.created_at).max(0)),
    })
}

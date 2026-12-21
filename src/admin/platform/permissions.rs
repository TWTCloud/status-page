use crate::error::Error;
use crate::http::admin::{identity, ApiProblem, SessionRequest};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct Rights {
    pub platform_admin: bool,
    pub can_create_organisations: bool,
}

impl Rights {
    pub(in super::super) fn can_create_organisations(self) -> bool {
        self.platform_admin || self.can_create_organisations
    }

    pub(super) fn require_admin(self) -> Result<Self, ApiProblem> {
        self.platform_admin.then_some(self).ok_or_else(ApiProblem::forbidden)
    }
}

pub(in super::super) fn current(conn: &Connection, session: &SessionRequest, now: i64) -> Result<Rights, ApiProblem> {
    let active = identity::session_in(conn, session.credential_digest(), now)?
        .filter(|active| active.account_id == session.identity.account_id)
        .ok_or_else(ApiProblem::unauthorized)?;
    let can_create_organisations = conn
        .query_row(
            "SELECT can_create_organisations FROM account WHERE id = ?1",
            [active.account_id],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    Ok(Rights {
        platform_admin: active.platform_admin,
        can_create_organisations,
    })
}

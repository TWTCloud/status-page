use super::{Account, Reply, ACCOUNT, SIGN_IN, SIGN_OUT};
use crate::crypto::Secret;
use crate::http::admin::status_admin::StatusNavigation;
use crate::http::admin::{time_zone_names, AdminState, ApiProblem, AppShell, Locale, NavigationLink, Shell, ZoneName};
use askama::Template;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};

#[derive(Clone, Copy)]
pub(super) enum AuthPage {
    SignIn,
    SecondFactor,
    Recover,
    EmailSignIn,
    Invite,
    InviteExisting,
    ResetDone,
}

impl AuthPage {
    fn is_recover(self) -> bool { matches!(self, Self::Recover) }
    fn is_existing_invite(self) -> bool { matches!(self, Self::InviteExisting) }
    fn is_sign_in(self) -> bool { matches!(self, Self::SignIn) }

    fn title(self) -> &'static str {
        match self {
            Self::SignIn => "identity.sign_in",
            Self::SecondFactor => "identity.two_factor",
            Self::Recover => "identity.forgot_password",
            Self::EmailSignIn => "identity.email_sign_in",
            Self::Invite | Self::InviteExisting => "identity.invitation",
            Self::ResetDone => "identity.password_reset",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::SignIn => "identity.sign_in_description",
            Self::SecondFactor => "identity.second_factor_description",
            Self::Recover => "identity.recover_description",
            Self::EmailSignIn => "identity.email_sign_in_description",
            Self::Invite | Self::InviteExisting => "identity.invite_description",
            Self::ResetDone => "identity.password_reset_description",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Notice {
    None,
    Failure,
    CodeRequested,
    PreferencesSaved,
}

impl Notice {
    fn text(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Failure => Some("identity.invalid_credentials"),
            Self::CodeRequested => Some("identity.code_requested"),
            Self::PreferencesSaved => Some("identity.preferences_saved"),
        }
    }

    fn error(self) -> bool {
        matches!(self, Self::Failure)
    }
}

#[derive(Template)]
#[template(path = "admin/identity/auth.html")]
struct AuthView<'a> {
    shell: Shell<'a>,
    detail: &'a str,
    page: AuthPage,
    notice: Notice,
}

pub(super) fn auth(page: AuthPage, locale: Locale, csrf: Option<&Secret>, notice: Notice, status: StatusCode) -> Reply {
    render(status, &AuthView {
        shell: Shell { locale, title: locale.text(page.title()), home_href: SIGN_IN.web, csrf_token: csrf.map(Secret::expose) },
        detail: locale.text(page.detail()),
        page,
        notice,
    })
}

pub(super) enum AccountPanel<'a> {
    Settings(Notice),
    Reauthenticate(Notice),
    Enrolment { setup: Option<&'a Secret>, notice: Notice },
    RecoveryCodes(&'a [Secret]),
}

impl AccountPanel<'_> {
    fn notice(&self) -> Notice {
        match self {
            Self::Settings(notice) | Self::Reauthenticate(notice) | Self::Enrolment { notice, .. } => *notice,
            Self::RecoveryCodes(_) => Notice::None,
        }
    }
}

#[derive(Template)]
#[template(path = "admin/identity/account.html")]
struct AccountView<'a> {
    shell: AppShell<'a>,
    account: &'a Account,
    enabled: bool,
    panel: AccountPanel<'a>,
    zones: &'static [ZoneName],
}

pub(super) async fn account_navigation(
    state: &AdminState, account: &Account, digest: [u8; 32],
) -> Result<StatusNavigation, ApiProblem> {
    Ok(super::super::super::access::account_status_navigation(state, account.id, digest, account.locale).await?)
}

pub(super) fn account(
    account: &Account, csrf: &Secret, panel: AccountPanel<'_>, status: StatusCode, status_navigation: &StatusNavigation,
) -> Reply {
    let locale = account.locale;
    let title = locale.text("identity.account");
    let current = NavigationLink { href: ACCOUNT.web, label: title, current: true };
    let mut navigation = vec![current];
    navigation.extend(status_navigation.links());
    render(status, &AccountView {
        shell: AppShell {
            page: Shell { locale, title, home_href: ACCOUNT.web, csrf_token: Some(csrf.expose()) },
            organisation: None,
            navigation: &navigation,
            breadcrumbs: &[current],
            account: None,
            sign_out: Some(SIGN_OUT.web),
        },
        account,
        enabled: account.seed.is_some(),
        panel,
        zones: time_zone_names(),
    })
}

fn render(status: StatusCode, template: &impl Template) -> Reply {
    Ok((status, Html(template.render().map_err(|_| ApiProblem::internal())?)).into_response())
}

pub(super) fn browser_locale(headers: &HeaderMap) -> Locale {
    let mut best = (0.0, Locale::En);
    for (tag, quality) in headers.get_all(header::ACCEPT_LANGUAGE).iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(','))
        .map(|language| {
            let (tag, quality) = language.trim().split_once(';').unwrap_or((language.trim(), "q=1"));
            let quality = quality.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok()).unwrap_or_default();
            (tag.split('-').next().unwrap_or_default(), quality)
        })
    {
        if quality > best.0 && quality <= 1.0 && (tag.eq_ignore_ascii_case("fr") || tag.eq_ignore_ascii_case("en")) {
            best = (quality, Locale::from_language_tag(tag));
        }
    }
    best.1
}

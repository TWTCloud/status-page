use super::super::providers::{is_proxy, label, Provider, Providers};
use super::super::repository::LinkedIdentity;
use super::super::{password, Digest, Identity};
use super::{Account, Reply, ACCOUNT, SIGN_IN, SIGN_OUT};
use crate::crypto::Secret;
use crate::http::admin::contract::Confirmation;
use crate::http::admin::status_admin::StatusNavigation;
use crate::http::admin::{time_zone_names, AdminState, ApiProblem, AppShell, Locale, NavigationLink, Shell, ZoneName};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use serde::Serialize;

#[derive(Clone, Copy)]
pub(super) enum AuthPage {
    SignIn { sign_up: bool },
    SecondFactor,
    Recover,
    EmailSignIn,
    Invite,
    InviteExisting,
    SignUp,
    ResetDone,
    /// Moves on to an identity provider after a form.
    Continue,
    /// A sign-in through a provider or the proxy that did not open a session.
    Refused,
}

impl AuthPage {
    fn is_recover(self) -> bool { matches!(self, Self::Recover) }
    fn is_existing_invite(self) -> bool { matches!(self, Self::InviteExisting) }
    fn is_sign_in(self) -> bool { matches!(self, Self::SignIn { .. }) }

    fn title(self) -> &'static str {
        match self {
            Self::SignIn { .. } => "identity.sign_in",
            Self::SecondFactor => "identity.two_factor",
            Self::Recover => "identity.forgot_password",
            Self::EmailSignIn => "identity.email_sign_in",
            Self::Invite | Self::InviteExisting => "identity.invitation",
            Self::SignUp => "identity.sign_up",
            Self::ResetDone => "identity.password_reset",
            Self::Continue => "identity.continue_title",
            Self::Refused => "identity.sign_in",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::SignIn { .. } => "identity.sign_in_description",
            Self::SecondFactor => "identity.second_factor_description",
            Self::Recover => "identity.recover_description",
            Self::EmailSignIn => "identity.email_sign_in_description",
            Self::Invite | Self::InviteExisting => "identity.invite_description",
            Self::SignUp => "identity.sign_up_description",
            Self::ResetDone => "identity.password_reset_description",
            Self::Continue => "identity.continue_description",
            Self::Refused => "identity.refused_description",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Notice {
    None,
    Failure,
    CodeRequested,
    SignUpRequested,
    SignUpInvalid,
    PreferencesSaved,
    ProviderUnknown,
    ExternalExpired,
    ExternalUnreachable,
    ExternalDenied,
    ExternalInvalid,
    ExternalUnknown,
    ExternalInvitation,
    ExternalExisting,
    ProxyMissing,
    NotReauthenticated,
    LinkAlready,
    LinkTaken,
    LinkNotFresh,
    UnlinkLast,
}

impl Notice {
    /// What the JSON API calls this notice: the key of its message, without the catalogue's prefix.
    pub(super) fn code(self) -> &'static str {
        self.text().and_then(|key| key.strip_prefix("identity.")).unwrap_or("none")
    }

    fn text(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Failure => Some("identity.invalid_credentials"),
            Self::CodeRequested => Some("identity.code_requested"),
            Self::SignUpRequested => Some("identity.sign_up_requested"),
            Self::SignUpInvalid => Some("identity.sign_up_invalid"),
            Self::PreferencesSaved => Some("identity.preferences_saved"),
            Self::ProviderUnknown => Some("identity.provider_unknown"),
            Self::ExternalExpired => Some("identity.external_expired"),
            Self::ExternalUnreachable => Some("identity.external_unreachable"),
            Self::ExternalDenied => Some("identity.external_denied"),
            Self::ExternalInvalid => Some("identity.external_invalid"),
            Self::ExternalUnknown => Some("identity.external_unknown"),
            Self::ExternalInvitation => Some("identity.external_invitation"),
            Self::ExternalExisting => Some("identity.external_existing"),
            Self::ProxyMissing => Some("identity.proxy_missing"),
            Self::NotReauthenticated => Some("identity.not_reauthenticated"),
            Self::LinkAlready => Some("identity.link_already"),
            Self::LinkTaken => Some("identity.link_taken"),
            Self::LinkNotFresh => Some("identity.link_not_fresh"),
            Self::UnlinkLast => Some("identity.unlink_last"),
        }
    }

    fn error(self) -> bool {
        !matches!(
            self,
            Self::None | Self::CodeRequested | Self::SignUpRequested | Self::PreferencesSaved | Self::LinkAlready
        )
    }
}

/// Where the continue page sends the browser.
pub(super) struct Destination<'a> {
    pub label: &'a str,
    pub url: &'a str,
}

#[derive(Template)]
#[template(path = "admin/identity/auth.html")]
struct AuthView<'a> {
    shell: Shell<'a>,
    detail: &'a str,
    page: AuthPage,
    notice: Notice,
    providers: &'a [Provider],
    proxy: bool,
    local: bool,
    destination: Option<Destination<'a>>,
}

pub(super) fn auth(
    providers: &Providers, page: AuthPage, locale: Locale, csrf: Option<&Secret>, notice: Notice, status: StatusCode,
) -> Reply {
    auth_view(providers, page, locale, csrf, notice, status, None)
}

pub(super) fn auth_continue(providers: &Providers, locale: Locale, destination: Destination<'_>) -> Reply {
    auth_view(providers, AuthPage::Continue, locale, None, Notice::None, StatusCode::OK, Some(destination))
}

#[allow(clippy::too_many_arguments)]
fn auth_view(
    providers: &Providers, page: AuthPage, locale: Locale, csrf: Option<&Secret>, notice: Notice, status: StatusCode,
    destination: Option<Destination<'_>>,
) -> Reply {
    render(status, &AuthView {
        shell: Shell { locale, title: locale.text(page.title()), home_href: SIGN_IN.web, csrf_token: csrf.map(Secret::expose) },
        detail: locale.text(page.detail()),
        page,
        notice,
        providers: providers.entries(),
        proxy: providers.proxy_enabled(),
        local: providers.local_enabled(),
        destination,
    })
}

pub(super) enum AccountPanel<'a> {
    Settings(Notice),
    Reauthenticate(Notice, Option<&'a str>),
    Enrolment { setup: Option<&'a Secret>, notice: Notice },
    RecoveryCodes(&'a [Secret]),
}

impl AccountPanel<'_> {
    pub(super) fn notice(&self) -> Notice {
        match self {
            Self::Settings(notice) | Self::Reauthenticate(notice, _) | Self::Enrolment { notice, .. } => *notice,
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
    sources: Sources<'a>,
    confirm: Confirm,
}

/// What the confirmation page asks for besides the linked providers.
struct Confirm {
    password: bool,
    code: bool,
    /// Why there is no form to fill in.
    missing: Option<&'static str>,
}

impl Confirm {
    fn new(rule: Confirmation, password: bool, factor: bool) -> Self {
        let possible = rule != Confirmation::Nothing
            && (password || !rule.asks_password())
            && (factor || !rule.asks_code());
        let missing = (!possible).then_some(match rule {
            Confirmation::Nothing => "identity.reauth_not_asked",
            _ if !password => "identity.reauth_requires_password",
            _ => "identity.reauth_requires_totp",
        });
        Self {
            password: possible && rule.asks_password(),
            code: possible && rule.asks_code(),
            missing,
        }
    }

    fn form(&self) -> bool {
        self.password || self.code
    }
}

/// The identity providers on the account page.
#[derive(Serialize)]
pub(super) struct Sources<'a> {
    linked: Vec<LinkedSource<'a>>,
    /// The providers the account may still link.
    available: Vec<&'a Provider>,
    /// Whether the account may link the identity the proxy asserts.
    proxy: bool,
    /// The linked providers that can confirm a recent sign-in.
    reauthenticate: Vec<&'a Provider>,
    /// Whether the account has a password, needed to set up or change two-factor authentication.
    password: bool,
}

impl<'a> Sources<'a> {
    pub(super) fn new(providers: &'a Providers, linked: &'a [LinkedIdentity], password: bool) -> Self {
        let is_linked = |name: &str| linked.iter().any(|identity| identity.provider == name);
        Self {
            linked: linked
                .iter()
                .map(|identity| LinkedSource { id: identity.id, label: label(providers, &identity.provider) })
                .collect(),
            available: providers.entries().iter().filter(|provider| !is_linked(&provider.name)).collect(),
            proxy: providers.proxy_enabled() && !linked.iter().any(|identity| is_proxy(&identity.provider)),
            reauthenticate: providers
                .entries()
                .iter()
                .filter(|provider| provider.reauthenticates && is_linked(&provider.name))
                .collect(),
            password,
        }
    }

    fn shown(&self) -> bool {
        !self.linked.is_empty() || !self.available.is_empty() || self.proxy
    }
}

#[derive(Serialize)]
struct LinkedSource<'a> {
    id: i64,
    label: &'a str,
}

/// What the account page shows besides its panel.
pub(super) struct AccountScreen {
    account: Account,
    navigation: StatusNavigation,
    linked: Vec<LinkedIdentity>,
    confirmation: Confirmation,
}

impl AccountScreen {
    pub(super) async fn load(
        identity: &Identity,
        state: &AdminState,
        account: Account,
        digest: Digest,
    ) -> Result<Self, ApiProblem> {
        let navigation = super::super::super::access::workspace_navigation(
            state,
            account.id,
            digest,
            account.platform_admin,
            account.locale,
            None,
        )
        .await?;
        let linked = identity.linked_identities(account.id).await?;
        let confirmation = identity.store.read(Confirmation::load).await?;
        Ok(Self {
            account,
            navigation,
            linked,
            confirmation,
        })
    }

    pub(super) fn render(
        &self,
        providers: &Providers,
        csrf: &Secret,
        panel: AccountPanel<'_>,
        status: StatusCode,
    ) -> Reply {
        let password = password::usable(&self.account.password);
        let confirm = Confirm::new(self.confirmation, password, self.account.seed.is_some());
        let sources = Sources::new(providers, &self.linked, password);
        account(&self.account, csrf, panel, status, &self.navigation, sources, confirm)
    }
}

fn account(
    account: &Account,
    csrf: &Secret,
    panel: AccountPanel<'_>,
    status: StatusCode,
    status_navigation: &StatusNavigation,
    sources: Sources<'_>,
    confirm: Confirm,
) -> Reply {
    let locale = account.locale;
    let title = locale.text("identity.account");
    let current = NavigationLink {
        href: ACCOUNT.web,
        label: title,
        current: true,
    };
    render(
        status,
        &AccountView {
            shell: AppShell {
                page: Shell {
                    locale,
                    title,
                    home_href: ACCOUNT.web,
                    csrf_token: Some(csrf.expose()),
                },
                navigation: status_navigation,
                breadcrumbs: &[current],
                account: None,
                sign_out: Some(SIGN_OUT.web),
            },
            account,
            enabled: account.seed.is_some(),
            panel,
            zones: time_zone_names(),
            sources,
            confirm,
        },
    )
}

fn render(status: StatusCode, template: &impl Template) -> Reply {
    Ok((status, Html(template.render().map_err(|_| ApiProblem::internal())?)).into_response())
}

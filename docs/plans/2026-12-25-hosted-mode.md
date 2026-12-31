# Hosted mode: quotas and open sign-up

First two lots of phase 6 of the [design](../design/all-in-one.md) (§6, §7, §11). Custom domains
are a separate pull request. No price, payment or licence: they are not decided, and nothing here
depends on them.

Sections 1 and 2 describe the original quotas and sign-up rules. [#189](https://github.com/TWTCloud/twt-status/pull/189)
added the target policy, per-host limits and email quotas. [#191](https://github.com/TWTCloud/twt-status/pull/191)
added the React screens for organisation limits, sign-up and allowed targets. See the
[operator guide](../operations/hosted-mode.md) for the current settings.

## 1. Choices

| Question | Choice | Why |
| --- | --- | --- |
| Shape of a quota | Four optional numbers per organisation: monitors, pages, private collectors, minimum interval | Named plans can come later as presets; the operator needs the limits first |
| No limit | An absent number | A self-hosted instance has no row, so no limit and no change |
| Storage | One `setting` row per organisation (`quota.organisation.{id}`), one for sign-up (`sign_up`) | No migration: going back to the previous version keeps working, and the two open chains that both add a migration 0023 do not get a third one. The row is removed with its organisation, because SQLite may give the identifier again |
| Where quotas apply | In the three functions that write a monitor, a page or a collector, inside the write transaction | Every path goes through them: screens, API, copy, file import. Two requests at once cannot exceed a limit, SQLite has one writer |
| Pending sign-ups | Not stored: the emailed code is the expiry sealed with the instance key and bound to the address | Nobody can fill the database with unconfirmed accounts, and there is nothing to purge |
| Opening sign-up | A switch for platform administrators, closed by default, refused without mail or without the four limits | Unlimited anonymous organisations are never wanted |

## 2. Rules

- **Counting.** Every monitor counts, groups and paused ones included. Every page counts, drafts
  included. Shared collectors belong to the platform and never count.
- **Interval.** The minimum applies to the interval and the retry interval, when a monitor is
  created and when it is changed. Groups make no check and are not concerned.
- **Lowering a quota** deletes nothing and slows nothing down. The organisation keeps what it has,
  cannot add more, and must respect the minimum interval at the next change of each monitor. The
  platform screen shows usage next to the limits.
- **Suspension.** The schema and every query already knew it; nothing could set it. A platform
  administrator now can: checks stop, pages answer 404, members lose access, nothing is deleted.
- **Sign-up.** Address, emailed code valid one hour, then password and organisation name. The
  answer is the same whether or not the address has an account. The new account owns one
  organisation with the quotas chosen for sign-ups, and may not create others.
- **Limits against abuse.** Per network (an IPv4 address or an IPv6 /64): 5 codes an hour and 3
  accounts a day, on top of the shared limit on authentication. Per address: one code a minute, 5 a
  day. For the instance: 100 codes an hour. All use the existing `login_throttle` table, which
  holds digests only.

## 3. Pieces

| Piece | File |
| --- | --- |
| Quota, counting, checks | `src/store/quotas.rs` |
| Platform API and screens | `src/admin/platform/organisations.rs` and its `api.rs`, `web.rs` |
| React platform screen | `console/src/pages/platform-organisations.tsx` |
| Sign-up | `src/admin/identity/signup.rs`, routes in `src/admin/identity/web/mod.rs` |
| Operation guide | `docs/operations/hosted-mode.md` |

## 4. Before opening sign-up to the Internet

The [target policy](2026-12-25-target-policy.md) is off by default. The platform sign-up settings
show a warning while it is off. Follow the [steps before turning it on](../operations/hosted-mode.md#before-turning-it-on)
and the [open sign-up instructions](../operations/hosted-mode.md#open-sign-up).

1. **Allowed targets.** When enabled, the policy checks monitors on the built-in and shared
   collectors, including Test now, and notification destinations within its scope.
2. **Mail sent by organisations.** Invitations and email channels count towards the daily email
   quota. This quota is required alongside the original four when opening sign-up.
3. **Per-host limit.** When the policy is on, the built-in and active shared collectors divide
   twelve checks a minute per host, with at least one check per collector.

## 5. Not done here

- Named plans, allowed monitor types, retention and channel limits (§6), search in the list of
  organisations, abuse reports, data export and account deletion (§6, privacy).
- A challenge such as a CAPTCHA, and a list of disposable addresses.

## 6. Checks

`tests/hosted_mode.rs` and the unit tests of the two modules, run by the CI of the pull request
only. Nothing was built or run locally.

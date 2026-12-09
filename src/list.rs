//! `clauth list` — a human-readable account table.
//!
//! Renders over the typed entries `daemon::build_profile_entries` produces —
//! the same entries `build_status` serializes into the body `clauth status
//! --json` prints — so every column sourced from those entries cannot drift
//! from `status`. The codex roster renders as its own section under that
//! table, over the entries `daemon::build_codex_entries` produces, which
//! `build_status` appends after the claude ones. Presentation only: it reads
//! the on-disk usage caches `build_status` reads and never fetches.
//!
//! Three facts do NOT come from the entries, because they carry none of them:
//! the `keyless` flag (read off `config`) and the `canceled` and org-refused
//! flags (read off the per-profile usage cache). All three surface in the
//! trailing state marker, so this table shows three states `status --json`
//! does not expose. All three are claude-only: a codex row reads none of them.

use anyhow::Result;
use chrono::NaiveDate;

use crate::codex_profiles::CodexState;
use crate::daemon::{PlanEndEntry, ProfileEntry, build_codex_entries, build_profile_entries};
use crate::format::{col_width, format_pct, pad_cells};
use crate::harness::Harness;
use crate::out::out;
use crate::profile::{AppConfig, load_config};
use crate::profile_json::Window;
use crate::usage::render_plan_date;

/// `clauth list [--all|--disabled]` — print the account table. `include_disabled`
/// mirrors `build_profile_entries`'s flag: disabled profiles are hidden by
/// default (the active profile is always kept, disabled or not). A codex
/// profile has no disabled state, so the flag leaves the codex section alone.
pub(crate) fn run(include_disabled: bool) -> Result<()> {
    let config = load_config()?;
    let entries = build_profile_entries(
        &config,
        config.state.refresh_interval_ms,
        None,
        include_disabled,
        &crate::claude_jobs::job_trees(),
    );
    out!("{}", render_table(&config, &entries));
    Ok(())
}

/// One rendered table row. Three sources for a claude row, because the status
/// entry carries only the first: a single `build_profile_entries` profile
/// entry, `config` for the keyless flag, and the profile's own
/// `usage_cache.json` for the canceled and org-refused ones (via
/// `profile_json::is_canceled_cached`). A codex row reads its entry alone.
struct Row {
    /// `*` for the active profile, a space otherwise.
    marker: char,
    name: String,
    /// Tier for an anthropic account (`Max`), else the provider name for a
    /// third-party one; a codex account's ChatGPT plan, else `-`, since its
    /// provider names no plan. Typed off the entry's `tier` field, keeping this
    /// in lockstep with `status`. A canceled subscription reads as its
    /// post-cancellation tier (`Free`) here; [`Row::state_suffix`] is what names
    /// the cancellation.
    plan: String,
    /// 5h / 7d window utilization as `NN%` (share consumed), `-` when no cache.
    five_h: String,
    seven_d: String,
    /// Fork (CUB-6720): every other live window the entry carries — a claude
    /// account's per-model weeks (`7d fable`), a codex account's per-model and
    /// code-review limits — as `(label, NN%)`, in the entry's own order.
    extra: Vec<(String, String)>,
    /// Fork (CUB-6720): a codex account's credits and unavailable models, as
    /// one trailing note (`credits 0; gpt-6-astra off until 12-10 07:38`).
    codex_note: String,
    /// The third-party base url, or `-` for the default Anthropic endpoint.
    endpoint: String,
    disabled: bool,
    /// The MCP roster's own `keyless` flag, spelled the same so the two
    /// surfaces cannot drift.
    keyless: bool,
    canceled: bool,
    /// The organization refuses the account, named apart from `canceled`.
    org_refused: bool,
    /// The entry's distrusted-reading flag, rendered as `(stale)`.
    stale: bool,
    /// Labels for dead credentials the user must act on. Two sources that
    /// can both fire on one hybrid (an OAuth pair plus a provider endpoint):
    /// `auth_status: "broken"` (the OAuth credential is dead — re-auth) and
    /// `fetch_status: "AuthExpired"` (the usage credential is dead and will not
    /// self-heal). The `key rejected` label additionally reads the durable
    /// key-rejected verdict ([`crate::fallback::third_party_key_rejected`])
    /// directly, so a hybrid whose key the provider refused is marked even when
    /// a live daemon's OAuth store still reads the pair as Fresh. This table has
    /// no freshness column, so without the suffix the stale window percentages
    /// above read as ordinary live numbers.
    ///
    /// Four fetch labels, because that state has four causes and they want
    /// different actions: a stored session lapsed (`login expired`), none was
    /// ever stored (`login needed`), an api key the provider rejected
    /// (`key rejected`), or a setup token the usage probe saw refused
    /// (`token rejected`). An api-key account reaches the second the moment it
    /// gets a typed provider whose quota rides a separate credential, and
    /// "expired" would tell that user to renew something they never had; a
    /// non-Alibaba api-key account reaches only the third, since it has no
    /// session to lapse, and an OAuth account whose sessions run on a setup
    /// token reaches the fourth.
    usage_login: [Option<&'static str>; 2],
}

impl Row {
    /// `today` is the local day a published plan end is printed against.
    fn from_entry(config: &AppConfig, entry: &ProfileEntry, today: Option<NaiveDate>) -> Self {
        let typed_name = &entry.name;
        // A codex row reads its entry alone. The claude-only reads below would
        // answer off a file the codex name shares: a claude body can sit in a
        // codex profile's `usage_cache.json` — the writer refuses to add one
        // now, but a file an older build wrote survives, and both bodies are
        // one `UsageInfo` type, so the read side cannot tell them apart.
        let claude = entry.harness != Harness::Codex.as_str();
        let profile = if claude {
            config.find(typed_name)
        } else {
            None
        };
        // A third-party account renders its own headroom in these columns —
        // its live cached bars, or the wallet a scalar provider publishes —
        // rather than the store-derived windows the walk judges, and that
        // holds for the accounts whose provider now publishes 5h/7d windows
        // too: the columns stay the provider's figures.
        let (five_h, seven_d) = match profile {
            Some(p) if p.usage_cache_is_third_party() => {
                let (five, seven) = crate::profile_json::third_party_columns(p);
                (
                    five.unwrap_or_else(|| "-".to_string()),
                    seven.unwrap_or_else(|| "-".to_string()),
                )
            }
            _ => (
                window_pct(&entry.windows, crate::usage::LABEL_5H),
                window_pct(&entry.windows, crate::usage::LABEL_7D),
            ),
        };
        let tier =
            entry
                .tier
                .as_deref()
                .unwrap_or(if claude { entry.provider.as_str() } else { "-" });
        Row {
            marker: if entry.active { '*' } else { ' ' },
            name: entry.name.as_str().to_string(),
            // When the plan ends or renews rides its cell, in plain ASCII like
            // all CLI text: `Ultra (renews 2026-12-03)`, `Ultra (ends
            // 2026-11-20)`, and `Ultra (ended 2026-11-02)` once today is past
            // the end the entry publishes.
            plan: match (entry.plan_end.as_ref().and_then(PlanEndEntry::read), today) {
                (Some(end), Some(today)) => {
                    format!(
                        "{tier} ({} {})",
                        end.verb(today),
                        render_plan_date(end.day())
                    )
                }
                _ => tier.to_string(),
            },
            five_h,
            seven_d,
            extra: entry
                .windows
                .iter()
                .filter(|w| {
                    ![
                        crate::usage::LABEL_5H,
                        crate::usage::LABEL_7D,
                        crate::usage::LABEL_30D,
                    ]
                    .contains(&w.label.as_str())
                })
                .map(|w| (w.label.clone(), format_pct(w.utilization_pct)))
                .collect(),
            codex_note: if claude {
                String::new()
            } else {
                codex_note(typed_name)
            },
            endpoint: entry.base_url.as_deref().unwrap_or("-").to_string(),
            disabled: entry.disabled,
            keyless: profile.is_some_and(|p| p.is_keyless()),
            canceled: profile.is_some_and(crate::profile_json::is_canceled_cached),
            org_refused: profile.is_some_and(crate::profile_json::is_org_refused_cached),
            stale: entry.stale,
            usage_login: [
                (entry.auth_status.as_str() == "broken").then_some("login expired"),
                profile
                    .is_some_and(|p| crate::fallback::third_party_key_rejected(p, typed_name))
                    .then(|| {
                        if profile.is_some_and(crate::usage::dead_login_is_setup_token) {
                            crate::format::DIAG_TOKEN_REJECTED
                        } else {
                            crate::format::DIAG_KEY_REJECTED
                        }
                    })
                    .or_else(|| {
                        (entry.fetch_status.as_deref() == Some("AuthExpired")).then(|| {
                            profile.map_or("login needed", crate::format::auth_expired_label)
                        })
                    }),
            ],
        }
    }

    /// Trailing state marker: `(disabled)`, `(keyless)`, `(canceled)`,
    /// `(org refused)`, `(stale)`, `(login expired)` / `(login needed)` /
    /// `(key rejected)` / `(token rejected)`, or any combination. All render rather than one winning — a user usually
    /// disables an account BECAUSE it died, so letting `disabled` mask
    /// `canceled` is the erasure the Fallback tab's stacked pills already exist
    /// to prevent. One exception: the two dead-credential sources can render
    /// the SAME label (`login expired` from a broken OAuth pair and from a
    /// lapsed console), and the identical label twice says nothing the once
    /// does, so adjacent duplicates collapse. This table has no status column,
    /// so the suffix is the only place any of these facts can appear.
    fn state_suffix(&self) -> String {
        let mut states: Vec<&str> = [
            (self.disabled, "disabled"),
            (self.keyless, "keyless"),
            (self.canceled, "canceled"),
            (self.org_refused, crate::format::DIAG_ORG_REFUSED),
            (self.stale, "stale"),
        ]
        .into_iter()
        .filter_map(|(on, label)| on.then_some(label))
        .collect();
        for label in self.usage_login {
            if let Some(l) = label
                && !states.contains(&l)
            {
                states.push(l);
            }
        }
        if states.is_empty() {
            return String::new();
        }
        format!(" ({})", states.join(", "))
    }
}

/// Fork (CUB-6720): a codex account's credits balance and the models its
/// server says are unavailable now, off its own usage cache; empty when the
/// cache holds neither.
fn codex_note(name: &crate::profile::ProfileName) -> String {
    let Some(usage) = crate::profile_cache::load_profile_cache::<crate::usage::UsageInfo>(
        name,
        crate::profile_cache::USAGE_CACHE_FILE,
    ) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(c) = &usage.codex_credits {
        parts.push(if c.unlimited {
            "credits unlimited".to_string()
        } else {
            format!("credits {}", c.balance.as_deref().unwrap_or("-"))
        });
    }
    for m in usage.codex_models.iter().filter(|m| !m.available) {
        let until = m
            .available_at
            .as_deref()
            .and_then(crate::usage::iso_to_epoch_secs)
            .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
            .map(|t| {
                format!(
                    " until {}",
                    t.with_timezone(&chrono::Local).format("%m-%d %H:%M")
                )
            })
            .unwrap_or_default();
        parts.push(format!("{} off{until}", m.model));
    }
    parts.join("; ")
}

/// The labels of `rows`' extra windows, first-seen order, each once.
fn extra_labels(rows: &[Row]) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();
    for r in rows {
        for (label, _) in &r.extra {
            if !labels.contains(label) {
                labels.push(label.clone());
            }
        }
    }
    labels
}

/// A row's figure under extra column `label`, `-` when it has no such window.
fn extra_cell<'a>(row: &'a Row, label: &str) -> &'a str {
    row.extra
        .iter()
        .find(|(l, _)| l == label)
        .map_or("-", |(_, pct)| pct.as_str())
}

/// The `utilization_pct` of the window labeled `label`, formatted via
/// [`format_pct`] (at most two decimals); `-` when the profile has no cache
/// or no such window.
fn window_pct(windows: &[Window], label: &str) -> String {
    windows
        .iter()
        .find(|w| w.label == label)
        .map(|w| format_pct(w.utilization_pct))
        .unwrap_or_else(|| "-".to_string())
}

fn render_table(config: &AppConfig, entries: &[ProfileEntry]) -> String {
    // `clauth list` is single-shot: no live lease to consult, so the stamp
    // derived from the cache keeps its derived form.
    let codex_entries = build_codex_entries(
        &CodexState::load().unwrap_or_default(),
        config.state.refresh_interval_ms,
        true,
    );
    if entries.is_empty() && codex_entries.is_empty() {
        return "no accounts yet. add one with `clauth login <name>`.\n".to_string();
    }

    // One clock read for the whole table, so no two rows judge a plan end
    // against different days.
    let today = crate::format::local_day(crate::usage::now_epoch_secs());
    let rows: Vec<Row> = entries
        .iter()
        .map(|e| Row::from_entry(config, e, today))
        .collect();
    let codex_rows: Vec<Row> = codex_entries
        .iter()
        .map(|e| Row::from_entry(config, e, today))
        .collect();

    // Each header is bound once: `col_width` sizes the column off the same
    // string the header row prints, so the two can never disagree. The two
    // window columns say `USED` because the table stands alone in a pipe, where
    // a bare `5H` over `42%` reads as headroom just as easily as consumption.
    let (h_name, h_codex, h_plan, h_5h, h_7d) = ("PROFILE", "CODEX", "PLAN", "5H USED", "7D USED");
    // Every column is sized over both sections, so the codex rows line up under
    // the claude ones. Endpoint is the claude section's last column, so it is
    // never padded and needs no width.
    let all = || rows.iter().chain(&codex_rows);
    let w_name = col_width(h_name, all().map(|r| r.name.as_str()).chain([h_codex]));
    let w_plan = col_width(h_plan, all().map(|r| r.plan.as_str()));
    let w_5h = col_width(h_5h, all().map(|r| r.five_h.as_str()));
    let w_7d = col_width(h_7d, all().map(|r| r.seven_d.as_str()));
    let columns = |name: &str, plan: &str, five_h: &str, seven_d: &str| {
        format!(
            "{}  {}  {}  {}",
            pad_cells(name, w_name, false),
            pad_cells(plan, w_plan, false),
            pad_cells(five_h, w_5h, true),
            pad_cells(seven_d, w_7d, true),
        )
    };

    // Fork (CUB-6720): each section's extra windows as columns after 7d,
    // headed by the window's own label (`7D FABLE USED`). Per section, so a
    // codex limit never adds an empty column to the claude rows.
    let extras = |section: &[Row]| -> (Vec<String>, String, Vec<String>) {
        let labels = extra_labels(section);
        let headers: Vec<String> = labels
            .iter()
            .map(|l| format!("{} USED", l.to_uppercase()))
            .collect();
        let widths: Vec<usize> = labels
            .iter()
            .zip(&headers)
            .map(|(l, h)| col_width(h, section.iter().map(|r| extra_cell(r, l))))
            .collect();
        let header: String = headers
            .iter()
            .zip(&widths)
            .map(|(h, w)| format!("  {}", pad_cells(h, *w, true)))
            .collect();
        let cells = section
            .iter()
            .map(|r| {
                labels
                    .iter()
                    .zip(&widths)
                    .map(|(l, w)| format!("  {}", pad_cells(extra_cell(r, l), *w, true)))
                    .collect()
            })
            .collect();
        (labels, header, cells)
    };

    // Two leading columns: the 1-char active marker and a separating space.
    let mut out = String::new();
    if !rows.is_empty() {
        let (_, extra_header, extra_cells) = extras(&rows);
        out.push_str(&format!(
            "  {}{extra_header}  ENDPOINT\n",
            columns(h_name, h_plan, h_5h, h_7d)
        ));
        for (r, extra) in rows.iter().zip(&extra_cells) {
            out.push_str(&format!(
                "{} {}{extra}  {}{}\n",
                r.marker,
                columns(&r.name, &r.plan, &r.five_h, &r.seven_d),
                r.endpoint,
                r.state_suffix(),
            ));
        }
    }
    if !codex_rows.is_empty() {
        if !rows.is_empty() {
            out.push('\n');
        }
        let (_, extra_header, extra_cells) = extras(&codex_rows);
        out.push_str(&format!(
            "  {}{extra_header}\n",
            columns(h_codex, h_plan, h_5h, h_7d)
        ));
        // No ENDPOINT cell, so the state suffix follows the last window cell.
        for (r, extra) in codex_rows.iter().zip(&extra_cells) {
            let note = if r.codex_note.is_empty() {
                String::new()
            } else {
                format!("  {}", r.codex_note)
            };
            out.push_str(&format!(
                "{} {}{extra}{}{note}\n",
                r.marker,
                columns(&r.name, &r.plan, &r.five_h, &r.seven_d),
                r.state_suffix(),
            ));
        }
    }
    out
}

#[cfg(test)]
#[path = "../tests/inline/list.rs"]
mod tests;

//! The small Discover components: `DiscoverStars.razor`, `RunReport.razor`,
//! `RefreshReport.razor`, `CandidateList.razor`, `CrateChips.razor` and the
//! save-status block of the Discover and crate headers.

use std::collections::HashMap;

use dioxus::prelude::*;
use tgd_core::discover::crates::CrateFilter;
use tgd_core::discover::seed_finder::{SeedCandidate, SeedKind, SeedOrigin};

use crate::notify;
use crate::router;
use crate::services::discover::{
    self as service, DEFAULT_DAILY_CAP, MAX_REQUESTS_PER_SEED, OutcomeKind, RELEASES_PER_STEP,
    SECONDS_PER_REQUEST,
};
use crate::services::discover_store::{self, SaveStatus};
use crate::services::{auth, crates};

/// Writes a signal unless its component is gone: a run may end after the page closed.
pub fn set_safe<T: 'static>(mut signal: Signal<T>, value: T) {
    if let Ok(mut w) = signal.try_write() {
        *w = value;
    }
}

/// "40 s" or "4 min": requests × the server's spacing.
#[must_use]
pub fn eta(requests: usize) -> String {
    duration(requests as f64 * SECONDS_PER_REQUEST as f64)
}

#[must_use]
pub fn duration(seconds: f64) -> String {
    if seconds < 90.0 {
        format!("{} s", seconds.ceil() as i64)
    } else {
        format!("{} min", (seconds / 60.0).ceil() as i64)
    }
}

#[must_use]
pub fn plural_suffix(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A 1–5 star picker for Discover. Clicking the current rating again clears it.
#[component]
pub fn DiscoverStars(value: Option<i32>, on_rate: EventHandler<i32>) -> Element {
    let v = value.unwrap_or(0);
    rsx! {
        span { class: "discover-stars", role: "radiogroup", aria_label: "Rating",
            for n in 1..=5 {
                button {
                    key: "{n}",
                    r#type: "button",
                    class: if v >= n { "discover-star on" } else { "discover-star " },
                    role: "radio",
                    aria_checked: if value == Some(n) { "true" } else { "false" },
                    aria_label: format!("{n} star{}", if n == 1 { "" } else { "s" }),
                    "data-star": "{n}",
                    onclick: crate::platform::on_ui(move |_| on_rate.call(if value == Some(n) { 0 } else { n })),
                    "★"
                }
            }
        }
    }
}

/// One line of a run's report. `css`: "good", "bad" or "".
#[derive(Clone, Debug, PartialEq)]
pub struct ReportLine {
    pub name: String,
    pub kind: String,
    pub text: String,
    pub css: &'static str,
}

/// What a long run is doing and what it found, one line per thing it checked,
/// so a press is never a silent no-op.
#[component]
pub fn RunReport(
    running: bool,
    now: String,
    meter: Element,
    done: Option<String>,
    results: Vec<ReportLine>,
) -> Element {
    rsx! {
        div {
            class: "discover-report",
            "data-refresh-report": "",
            "data-running": if running { "true" } else { "false" },
            role: "status",
            aria_live: "polite",
            if running {
                p { class: "discover-report-now", "data-refresh-progress": "", "{now}" }
                p { class: "discover-hint", "data-refresh-meter": "", {meter} }
            } else if let Some(done) = done {
                p { class: "discover-hint", "data-refresh-done": "", "{done}" }
            }
            if !results.is_empty() {
                ul { class: "discover-results", "data-refresh-results": "",
                    for (i, r) in results.iter().enumerate() {
                        li {
                            key: "{i}",
                            class: "discover-result {r.css}",
                            "data-result": "{r.name}",
                            "data-result-kind": "{r.kind}",
                            strong { "{r.name}" }
                            ": {r.text}"
                        }
                    }
                }
            }
        }
    }
}

/// What a refresh (or "Add & search") is doing and what it found, per seed.
#[component]
pub fn RefreshReport(genre: String) -> Element {
    notify::watch_discover();
    let Some(run) = service::run_of(&genre) else {
        return rsx! {};
    };
    let now = run
        .detail
        .clone()
        .unwrap_or_else(|| format!("Checking {}…", run.current.clone().unwrap_or_default()));
    let (h, m) = {
        let (_, _, _, h, m, _) = crate::browser::local_parts(run.started_at_ms);
        (h, m)
    };
    let done = format!(
        "{}, {h:02}:{m:02}: {} request{}.",
        run.title,
        run.requests,
        plural_suffix(run.requests)
    );
    let results: Vec<ReportLine> = run
        .results
        .iter()
        .map(|r| ReportLine {
            name: r.name.clone(),
            kind: r.kind.name().to_owned(),
            text: r.text.clone(),
            css: match r.kind {
                OutcomeKind::Queued => "good",
                OutcomeKind::Error | OutcomeKind::NotAdded => "bad",
                _ => "",
            },
        })
        .collect();
    let seed_no = (run.done + 1).min(run.total);
    let left = eta(service::requests_left(&run));
    let meter = rsx! {
        "{run.title} · seed {seed_no} of {run.total} · "
        span { "data-request-count": "", "{run.requests}" }
        " request{plural_suffix(run.requests)} so far · up to about {left} left (one Bandcamp request every {SECONDS_PER_REQUEST} s)"
    };
    rsx! {
        RunReport {
            running: run.running,
            now,
            meter,
            done: Some(done),
            results,
        }
    }
}

/// Seed suggestions. Nothing here is searched until it is added: "Add &
/// search" checks the Bandcamp page first and only then adds the seed.
/// "Add all" shows its cost before it runs.
#[component]
pub fn CandidateList(
    items: Vec<SeedCandidate>,
    #[props(default)] show_score: bool,
    #[props(default = true)] allow_add_all: bool,
) -> Element {
    notify::watch_discover();
    let mut errors = use_signal(HashMap::<String, String>::new);
    let mut asking = use_signal(|| None::<String>);
    let mut ask_url = use_signal(String::new);
    let mut cost = use_signal(|| None::<Vec<SeedCandidate>>);
    let usage = use_signal(|| (None::<i32>, DEFAULT_DAILY_CAP));

    if items.is_empty() {
        return rsx! {
            p { class: "discover-hint", "None." }
        };
    }
    let searching = service::searching();
    let fresh: Vec<SeedCandidate> = items
        .iter()
        .filter(|c| !service::is_watched(&c.key()))
        .cloned()
        .collect();

    let try_add = move |c: SeedCandidate, url: Option<String>| {
        let mut errors = errors;
        if let Ok(mut e) = errors.try_write() {
            e.remove(&c.key());
        }
        let key = c.key();
        let (kind, name) = (c.kind, c.name.clone());
        service::add_and_search(c, url, move |outcome| {
            if outcome.kind == OutcomeKind::NotAdded {
                if let Ok(mut e) = errors.try_write() {
                    e.insert(key.clone(), outcome.text);
                }
                if service::known_url_for(kind, &name).is_none() {
                    set_safe(asking, Some(key));
                }
                return;
            }
            set_safe(asking, None);
        });
    };

    let cost_block = if allow_add_all && fresh.len() > 1 {
        match cost() {
            None => {
                let fresh = fresh.clone();
                rsx! {
                    button {
                        class: "discover-button",
                        "data-add-all": "",
                        disabled: searching,
                        onclick: crate::platform::on_ui(move |_| {
                            cost.set(Some(fresh.clone()));
                            spawn(async move {
                                let u = service::usage().await;
                                set_safe(usage, u);
                            });
                        }),
                        "Add all {fresh.len()}"
                    }
                }
            }
            Some(list) => {
                let n = list.len();
                let requests = n * MAX_REQUESTS_PER_SEED;
                let unknown = list
                    .iter()
                    .filter(|c| service::known_url_for(c.kind, &c.name).is_none())
                    .count();
                let (used, cap) = usage();
                let used_text = used.map_or(String::new(), |u| format!("; {u} used so far today"));
                let over = used.filter(|u| requests as i64 > i64::from(cap - u));
                let confirm_list = list.clone();
                rsx! {
                    div {
                        class: "discover-cost",
                        "data-add-all-cost": "",
                        role: "alertdialog",
                        aria_label: "Cost of adding {n} seeds",
                        p {
                            "Add {n} seeds and search them on Bandcamp now? That is up to "
                            strong { "data-cost-requests": "", "{requests}" }
                            " requests ({n} × one release list and up to {RELEASES_PER_STEP} release pages), about "
                            strong { "data-cost-time": "", "{eta(requests)}" }
                            " at one request every {SECONDS_PER_REQUEST} s."
                        }
                        p { class: "discover-hint", "data-cost-cap": "",
                            "The server allows {cap} Bandcamp requests a day{used_text}."
                            if let Some(u) = over {
                                span { class: "discover-warn", "data-cost-over": "",
                                    " That is more than today's {(cap - u).max(0)} left: the rest stop with \"cap spent\" until tomorrow."
                                }
                            }
                        }
                        if unknown > 0 {
                            p { class: "discover-hint", "data-cost-unknown": "",
                                "{unknown} of them have no known Bandcamp page: each is tried as <name>.bandcamp.com and added only if that page exists."
                            }
                        }
                        div { class: "discover-toolbar",
                            button {
                                class: "discover-button buy",
                                "data-confirm-add-all": "",
                                onclick: crate::platform::on_ui(move |_| {
                                    cost.set(None);
                                    if let Some(first) = confirm_list.first() {
                                        service::add_all_and_search(&first.genre, confirm_list.clone());
                                    }
                                }),
                                "Add {n} and search"
                            }
                            button {
                                class: "discover-button",
                                "data-cancel-add-all": "",
                                onclick: move |_| cost.set(None),
                                "Cancel"
                            }
                        }
                    }
                }
            }
        }
    } else {
        rsx! {}
    };

    rsx! {
        {cost_block}
        ul { class: "discover-list discover-candidates",
            for c in items.iter().cloned() {
                {
                    let key = c.key();
                    let added = service::is_watched(&key);
                    let kind_word = if c.kind == SeedKind::Label { "label" } else { "artist" };
                    let detail = if c.origin == SeedOrigin::EtiLisaa {
                        c.reason.clone()
                    } else if show_score {
                        format!(
                            "{} track{}, {} rated 4★+, {} plays, score {}",
                            c.tracks,
                            if c.tracks == 1 { "" } else { "s" },
                            c.rated4,
                            c.plays,
                            score_text(c.score)
                        )
                    } else {
                        format!(
                            "{} track{}, {} rated 4★+",
                            c.tracks,
                            if c.tracks == 1 { "" } else { "s" },
                            c.rated4
                        )
                    };
                    let known = service::known_url_for(c.kind, &c.name)
                        .map_or(String::new(), |k| format!(" · {}", service::host_of(&k)));
                    let error = errors.read().get(&key).cloned();
                    let is_asking = asking().as_deref() == Some(key.as_str());
                    let kind_attr = format!("{:?}", c.kind);
                    let guess = service::guess_url(&c.name);
                    let (c1, c2, c3, c4) = (c.clone(), c.clone(), c.clone(), c.clone());
                    let key2 = key.clone();
                    rsx! {
                        li {
                            key: "{key}",
                            class: "discover-row",
                            "data-candidate": "{c.name}",
                            "data-candidate-kind": "{kind_attr}",
                            div { class: "discover-row-main",
                                span { class: "discover-row-title", "{c.name}" }
                                span { class: "discover-row-meta", "{kind_word} · {detail}{known}" }
                                if let Some(error) = error {
                                    span { class: "discover-warn", "data-add-error": "", "{error}" }
                                }
                            }
                            div { class: "discover-row-actions",
                                if added {
                                    span { class: "discover-hint", "data-added": "", "Watching" }
                                } else if is_asking {
                                    div { class: "discover-ask", "data-ask-url": "",
                                        span { class: "discover-hint", "No Bandcamp page known for {c.name}." }
                                        " "
                                        button {
                                            class: "discover-button",
                                            "data-guess-url": "",
                                            disabled: searching,
                                            title: "Checks the page before adding",
                                            onclick: crate::platform::on_ui(move |_| try_add(c1.clone(), Some(guess.clone()))),
                                            "Try {service::host_of(&service::guess_url(&c.name))}"
                                        }
                                        input {
                                            class: "discover-input",
                                            "data-ask-url-input": "",
                                            placeholder: "or paste https://….bandcamp.com",
                                            value: "{ask_url}",
                                            oninput: move |e| ask_url.set(e.value()),
                                        }
                                        button {
                                            class: "discover-button",
                                            "data-add-url": "",
                                            disabled: searching || ask_url().trim().is_empty(),
                                            onclick: crate::platform::on_ui(move |_| try_add(c2.clone(), Some(ask_url()))),
                                            "Add & search"
                                        }
                                        button {
                                            class: "discover-button subtle",
                                            "data-cancel-ask": "",
                                            onclick: move |_| {
                                                asking.set(None);
                                                errors.write().remove(&key2);
                                            },
                                            "Cancel"
                                        }
                                    }
                                } else {
                                    button {
                                        class: "discover-button",
                                        "data-add": "",
                                        disabled: searching,
                                        title: "Add to the watch list and look for its releases now",
                                        onclick: crate::platform::on_ui(move |_| {
                                            let c = c3.clone();
                                            errors.write().remove(&c.key());
                                            if service::known_url_for(c.kind, &c.name).is_none() {
                                                // Ask before spending a request on a guess.
                                                asking.set(Some(c.key()));
                                                ask_url.set(String::new());
                                                return;
                                            }
                                            try_add(c, None);
                                        }),
                                        "Add & search"
                                    }
                                    button {
                                        class: "discover-button subtle",
                                        "data-never": "",
                                        title: "Never suggest this name",
                                        onclick: crate::platform::on_ui(move |_| service::never_suggest(&c4.name)),
                                        "✕"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `{score:0.#}`: one decimal at most.
fn score_text(score: f64) -> String {
    let s = format!("{:.1}", score);
    s.strip_suffix(".0").map_or(s.clone(), str::to_owned)
}

/// A genre's own queue and its crates, side by side (ADR 20261025-54, "Crates").
#[component]
pub fn CrateChips(genre: String, #[props(default)] active: Option<String>) -> Element {
    notify::watch_crates();
    let mut creating = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let list = crates::crates_of(&genre);
    let g = genre.clone();
    let create = move || {
        let name = new_name();
        if name.trim().is_empty() {
            return;
        }
        let id = crates::create(&g, &name);
        set_safe(creating, false);
        set_safe(new_name, String::new());
        router::navigate(&format!("/discover/{g}/list/{id}/tracks"));
    };
    let create_on_enter = create.clone();
    rsx! {
        nav { class: "crate-chips", aria_label: "Lists in {genre}", "data-crate-chips": "",
            a {
                class: if active.is_none() { "crate-chip active" } else { "crate-chip " },
                href: "discover/{genre}",
                "data-crate-chip": "",
                "{genre} seeds"
            }
            for c in list {
                {
                    let to_hear = c.items.iter().filter(|i| crates::matches(i, CrateFilter::ToHear)).count();
                    let is_active = active.as_deref() == Some(c.id.as_str());
                    rsx! {
                        a {
                            key: "{c.id}",
                            class: if is_active { "crate-chip active" } else { "crate-chip " },
                            href: "discover/{genre}/list/{c.id}",
                            "data-crate-chip": "{c.id}",
                            title: c.note.clone(),
                            "{c.name} "
                            span { class: "discover-count", "data-crate-chip-count": "{to_hear}",
                                "{to_hear} to hear · {c.items.len()}"
                            }
                        }
                    }
                }
            }
            if creating() {
                span { class: "crate-new",
                    input {
                        class: "discover-input",
                        "data-new-crate-name": "",
                        placeholder: "List name, e.g. a friend's set",
                        value: "{new_name}",
                        oninput: move |e| new_name.set(e.value()),
                        onkeydown: crate::platform::on_ui(move |e: KeyboardEvent| {
                            if e.key() == Key::Enter {
                                create_on_enter();
                            } else if e.key() == Key::Escape {
                                creating.set(false);
                            }
                        }),
                    }
                    button {
                        class: "discover-button",
                        "data-create-crate": "",
                        disabled: new_name().trim().is_empty(),
                        onclick: crate::platform::on_ui(move |_| create()),
                        "Create"
                    }
                    button {
                        class: "discover-button subtle",
                        onclick: move |_| creating.set(false),
                        "Cancel"
                    }
                }
            } else {
                button {
                    class: "crate-chip new",
                    "data-new-crate": "",
                    onclick: move |_| creating.set(true),
                    "+ New list"
                }
            }
        }
    }
}

/// The header's save status: Discover and its crates share one store.
#[component]
pub fn SaveStatusBlock() -> Element {
    notify::watch_discover();
    let status = discover_store::status();
    let grant = move |_| {
        // Inside the click, so the consent popup is allowed. A token with the
        // new scope replaces the old one; then the queued events are saved.
        crate::platform::spawn(async {
            if auth::sign_in().await.is_some() {
                discover_store::retry().await;
            }
        });
    };
    let retry = move |_| crate::platform::spawn(discover_store::retry());
    rsx! {
        div { class: "discover-save", "data-save-status": status.name(),
            match status {
                SaveStatus::Saved => rsx! { span { "Saved to Drive" } },
                SaveStatus::Saving => rsx! { span { "Saving…" } },
                SaveStatus::Pending => rsx! { span { "Not saved yet" } },
                SaveStatus::Loading => rsx! { span { "Loading…" } },
                SaveStatus::NeedsConsent => rsx! {
                    span { class: "discover-warn", "Saved on this device only." }
                    button { class: "discover-button", "data-grant-appdata": "", onclick: crate::platform::on_ui(grant), "Allow saving to Drive" }
                },
                SaveStatus::Failed => rsx! {
                    span { class: "discover-warn", title: discover_store::status_detail(), "Could not save to Drive." }
                    button { class: "discover-button", onclick: crate::platform::on_ui(retry), "Retry" }
                },
            }
        }
    }
}

//! The Metrics page, handed to the tree: the metrics, the definition, the
//! values, and the one shown's course, parts and records.

use std::rc::Rc;

use ferrix_lode_core::metric::Group;

use super::{AroundRow, GroupRow, MetricsPageSignal, PartRow, View};
use crate::app::{Action, App};
use crate::lines::group as number;

/// The most values listed: the page is for the first ones.
const MOST_GROUPS: usize = 200;
/// The most parts of a value listed.
const MOST_PARTS: usize = 8;
/// The most records listed of the value shown; Logs has them all.
const MOST: usize = 300;

/// `value` as the markup's string.
fn s(value: impl AsRef<str>) -> Rc<str> {
    Rc::from(value.as_ref())
}

/// `group`'s value of the metric's field, or what it is of without one.
fn key(group: &Group) -> &str {
    if group.key.is_empty() {
        "everything"
    } else {
        &group.key
    }
}

/// `singular` for one, else with an `s`: `1 record`, `2 records`.
fn many(count: usize, singular: &str) -> String {
    format!(
        "{} {singular}{}",
        number(count as u64),
        if count == 1 { "" } else { "s" }
    )
}

/// The programs `group`'s records are of, the first few met.
fn sources(app: &App, group: &Group) -> String {
    let mut names: Vec<&str> = Vec::new();
    for entry in group
        .records
        .iter()
        .filter_map(|&at| app.log.entries.get(at))
    {
        let name = app.log.sources.name(entry.row.source);
        if !names.contains(&name) {
            names.push(name);
        }
        if names.len() == 4 {
            break;
        }
    }
    names.join(", ")
}

/// When `group`'s first and last record were.
fn extent(app: &App, group: &Group) -> (u64, u64) {
    let time = |at: Option<&usize>| {
        at.and_then(|&at| app.log.entries.get(at))
            .map_or(0, crate::data::Entry::time)
    };
    (time(group.records.first()), time(group.records.last()))
}

/// Hand `view` the Metrics page from `app`.
pub(super) fn show(view: &mut View, app: &App) {
    let page = view.metrics;
    let ui = &mut view.ui;
    let metrics = &app.metrics;
    let all = metrics.all();
    let shown = metrics.shown();
    let mut names: Vec<Rc<str>> = all.iter().map(|metric| s(&metric.name)).collect();
    // One not kept yet is the last, so the list says what is shown.
    let at = shown.map(|shown| {
        all.iter()
            .position(|metric| metric.name == shown.name)
            .unwrap_or_else(|| {
                names.push(s(format!("{} (not saved)", shown.name)));
                all.len()
            })
    });
    page.names.set(ui, names);
    page.name_on
        .set(ui, at.map_or(-1, |at| i32::try_from(at).unwrap_or(-1)));
    if *page.definition.get(ui) != *metrics.draft {
        page.definition.set(ui, s(&metrics.draft));
    }
    page.error.set(ui, s(metrics.error.unwrap_or("")));
    page.unsaved.set(ui, metrics.unsaved());
    page.own.set(ui, metrics.is_own());
    let groups = metrics.groups(&app.log, app.boot);
    let counted: usize = groups.iter().map(|group| group.counted).sum();
    page.summary.set(
        ui,
        s(format!(
            "{}{} · of {}",
            many(groups.len(), "value"),
            if groups.len() > MOST_GROUPS {
                format!(", the first {MOST_GROUPS} shown")
            } else {
                String::new()
            },
            many(counted, "record")
        )),
    );
    page.empty
        .set(ui, s("No record of this boot is counted by it."));
    let current = metrics.group_shown(&groups);
    page.groups.set(
        ui,
        groups
            .iter()
            .take(MOST_GROUPS)
            .map(|group| {
                let (first, last) = extent(app, group);
                GroupRow {
                    key: s(key(group)),
                    shown: s(group.shown.join(" · ")),
                    what: s(group
                        .parts
                        .iter()
                        .take(3)
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")),
                    detail: s(format!(
                        "{} → {} · {}",
                        app.at_hm(first),
                        app.at_hm(last),
                        sources(app, group)
                    )),
                    value: s(number(group.value)),
                    marked: group.marked > 0,
                    selected: current.is_some_and(|shown| shown.key == group.key),
                }
            })
            .collect(),
    );
    let (Some(group), Some(metric)) = (current, shown) else {
        return;
    };
    page.title.set(ui, s(key(group)));
    page.marked.set(ui, group.marked > 0);
    let (first, last) = extent(app, group);
    page.note.set(
        ui,
        s(format!(
            "{}{}{}, {} counted, over {}",
            if group.shown.is_empty() {
                String::new()
            } else {
                format!("{}. ", group.shown.join(" · "))
            },
            if group.marked > 0 {
                format!("{} marked. ", many(group.marked, "record"))
            } else {
                String::new()
            },
            many(group.records.len(), "record"),
            number(group.counted as u64),
            crate::app::duration(last - first)
        )),
    );
    let boot = app
        .boot()
        .map_or((0, 1), |boot| (boot.first_us, boot.last_us));
    let course = metrics.course(&app.log, group, boot);
    let most = course.iter().copied().max().unwrap_or(0).max(1) as f32;
    page.course.set(
        ui,
        course.iter().map(|&count| count as f32 / most).collect(),
    );
    page.course_from.set(ui, s(app.at_hm(boot.0)));
    page.course_to.set(ui, s(app.at_hm(boot.1)));
    let most = group.parts.first().map_or(1, |(_, value)| *value).max(1) as f32;
    page.parts.set(
        ui,
        group
            .parts
            .iter()
            .take(MOST_PARTS)
            .map(|(name, value)| PartRow {
                name: s(name),
                value: s(number(*value)),
                fraction: *value as f32 / most,
            })
            .collect(),
    );
    page.records.set(
        ui,
        group
            .records
            .iter()
            .rev()
            .take(MOST)
            .filter_map(|&at| app.log.entries.get(at))
            .map(|entry| AroundRow {
                level: i32::from(entry.row.level),
                time: s(app.at_ms(entry.time())),
                source: s(app.log.sources.name(entry.row.source)),
                text: s(super::rows::labelled(
                    entry,
                    entry.message().replace('\n', " \\n "),
                )),
                here: metric.filter.matches(&entry.record),
            })
            .collect(),
    );
    page.more.set(
        ui,
        s(if group.records.len() > MOST {
            format!(
                "The newest {MOST} of {}; Open in Logs has them all.",
                number(group.records.len() as u64)
            )
        } else {
            String::new()
        }),
    );
}

/// What a press on the page, or its definition typed, asks.
pub(super) fn action(app: &App, signal: MetricsPageSignal) -> Vec<Action> {
    let at = |i: i32| usize::try_from(i).unwrap_or(0);
    let groups = || app.metrics.groups(&app.log, app.boot);
    let action = match signal {
        MetricsPageSignal::Pick(i) => Some(Action::MetricPick(at(i))),
        MetricsPageSignal::Typed(text) => Some(Action::MetricText(text.to_string())),
        MetricsPageSignal::Accepted => Some(Action::MetricAccept),
        MetricsPageSignal::Cancelled => Some(Action::MetricCancel),
        MetricsPageSignal::Save => Some(Action::MetricSave),
        MetricsPageSignal::Remove => Some(Action::MetricRemove),
        MetricsPageSignal::Fresh => Some(Action::MetricNew),
        MetricsPageSignal::Group(i) => groups()
            .get(at(i))
            .map(|group| Action::MetricGroup(group.key.clone())),
        MetricsPageSignal::OpenInLogs => Some(Action::MetricInLogs(None)),
        MetricsPageSignal::Record(i) => app
            .metrics
            .group_shown(&groups())
            .and_then(|group| group.records.iter().rev().nth(at(i)).copied())
            .map(|record| Action::MetricInLogs(Some(record))),
    };
    action.into_iter().collect()
}

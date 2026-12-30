//! The Metrics page's state: the metrics there are, the one shown with its
//! definition as it is typed, and its groups over the boot shown.
//!
//! A metric is lode's (`ferrix_lode_core::metric`): a number made of the
//! records an expression matches, for each value of a field. lode's built-in
//! ones are definitions like any other: one saved under the same name takes
//! its place.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use ferrix_lode_core::label::BUILTIN;
use ferrix_lode_core::metric::{self, Group, Metric};

use crate::data::Log;

/// How many parts of the boot a group's course is drawn in.
pub const COURSE: usize = 72;

/// What the groups were made of: the boot, how many records, the last's
/// number, the definition.
type Key = (usize, usize, u64, String);

/// The page's state.
#[derive(Debug, Default)]
pub struct Metrics {
    /// The person's own, in their file's order.
    own: Vec<Metric>,
    /// Where they are kept.
    file: Option<PathBuf>,
    /// The definition shown, as typed.
    pub draft: String,
    /// The metric it last said.
    shown: Option<Metric>,
    /// What is wrong with it, if something is.
    pub error: Option<&'static str>,
    /// The group shown, the first when it is none of those there are.
    pub group: Option<String>,
    /// The groups last made.
    kept: RefCell<Option<(Key, Rc<Vec<Group>>)>>,
}

impl Metrics {
    /// The built-in metrics, the first shown.
    #[must_use]
    pub fn new() -> Self {
        let mut metrics = Metrics::default();
        let _ = metrics.current();
        metrics
    }

    /// The person's metrics from `path`, kept there from now on. What is wrong
    /// with the file, if something is.
    pub fn load(&mut self, path: PathBuf) -> Option<String> {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let problem = match metric::parse(&text) {
            Ok(own) => {
                self.own = own;
                // A file that does not read is not written over.
                self.file = Some(path);
                None
            }
            Err(error) => Some(format!(
                "{}: line {}: {}",
                path.display(),
                error.line,
                error.why
            )),
        };
        self.pick(0);
        problem
    }

    /// Every metric: the built-in ones, then the person's.
    #[must_use]
    pub fn all(&self) -> Vec<Metric> {
        // A test in lode's core holds every built-in metric to parse.
        metric::together(self.own.clone(), metric::parse(BUILTIN).unwrap_or_default())
    }

    /// The metric shown, once there is one ([`Metrics::current`]).
    #[must_use]
    pub fn shown(&self) -> Option<&Metric> {
        self.shown.as_ref()
    }

    /// The metric shown: the first of all until one is chosen.
    pub fn current(&mut self) -> Option<&Metric> {
        if self.shown.is_none() && self.draft.is_empty() {
            let first = self.all().into_iter().next();
            if let Some(first) = first {
                self.show(first);
            }
        }
        self.shown.as_ref()
    }

    /// Show `metric`.
    fn show(&mut self, metric: Metric) {
        self.draft.clone_from(&metric.text);
        self.shown = Some(metric);
        self.error = None;
        self.group = None;
    }

    /// Show metric `index` of [`Metrics::all`].
    pub fn pick(&mut self, index: usize) {
        if let Some(metric) = self.all().into_iter().nth(index) {
            self.show(metric);
        }
    }

    /// Show the metric named `name`; whether there is one.
    pub fn pick_named(&mut self, name: &str) -> bool {
        let found = self.all().into_iter().find(|metric| metric.name == name);
        found.map(|metric| self.show(metric)).is_some()
    }

    /// The definition typed so far.
    pub fn typed(&mut self, text: &str) {
        text.clone_into(&mut self.draft);
        self.error = metric::parse_one(text).err();
    }

    /// Take the definition typed; whether it reads.
    pub fn accept(&mut self) -> bool {
        match metric::parse_one(&self.draft) {
            Ok(metric) => {
                self.show(metric);
                true
            }
            Err(why) => {
                self.error = Some(why);
                false
            }
        }
    }

    /// The definition as it was before it was typed at.
    pub fn cancel(&mut self) {
        if let Some(metric) = self.shown.take() {
            self.show(metric);
        }
    }

    /// Begin a metric of the records `filter` finds.
    pub fn begin(&mut self, filter: &str) {
        let filter = filter.trim();
        self.draft = if filter.is_empty() {
            "\"New metric\" count by id".to_owned()
        } else {
            format!("\"New metric\" count where {filter} by id")
        };
        let _ = self.accept();
    }

    /// Whether the definition shown is not one kept under its name.
    #[must_use]
    pub fn unsaved(&self) -> bool {
        !self.all().iter().any(|metric| metric.text == self.draft)
    }

    /// Whether the metric shown is the person's, to be removed.
    #[must_use]
    pub fn is_own(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|shown| self.own.iter().any(|metric| metric.name == shown.name))
    }

    /// Keep the definition under its name. What to say of it.
    pub fn save(&mut self) -> String {
        if !self.accept() {
            return format!("not saved: {}", self.error.unwrap_or("it does not read"));
        }
        let Some(metric) = self.shown.clone() else {
            return "nothing to save".to_owned();
        };
        let name = metric.name.clone();
        match self.own.iter_mut().find(|each| each.name == name) {
            Some(before) => *before = metric,
            None => self.own.push(metric),
        }
        self.store().unwrap_or(format!("“{name}” saved"))
    }

    /// Forget the person's metric shown; the built-in one of its name, if
    /// there is one, is there again. What to say of it.
    pub fn remove(&mut self) -> String {
        let Some(name) = self.shown.as_ref().map(|metric| metric.name.clone()) else {
            return "nothing to remove".to_owned();
        };
        self.own.retain(|metric| metric.name != name);
        if !self.pick_named(&name) {
            self.pick(0);
        }
        self.store().unwrap_or(format!("“{name}” removed"))
    }

    /// Write the person's metrics, beside their file and then over it. What
    /// went wrong, if something did.
    fn store(&self) -> Option<String> {
        let path = self.file.as_ref()?;
        let mut text = String::from(
            "# lode-viewer's metrics, one a line, in the order shown (docs/LOGGING.md §7.7):\n\
             #   metric \"NAME\" [count | sum FIELD | max FIELD] [where EXPRESSION]\n\
             #          [by FIELD] [show FIELD, ...] [split FIELD] [mark EXPRESSION]\n",
        );
        for metric in &self.own {
            text.push_str(&format!("metric {}\n", metric.text));
        }
        let beside = path.with_extension("rules.new");
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&beside, text))
            .and_then(|()| std::fs::rename(&beside, path))
            .err()
            .map(|error| format!("{}: {error}", path.display()))
    }

    /// The metric's groups over boot `boot` of `log`, their records by their
    /// place in the log; made once for the records there are.
    #[must_use]
    pub fn groups(&self, log: &Log, boot: usize) -> Rc<Vec<Group>> {
        let Some(metric) = &self.shown else {
            return Rc::default();
        };
        let key = (boot, log.entries.len(), log.last_seq, metric.text.clone());
        if let Some((was, groups)) = &*self.kept.borrow()
            && *was == key
        {
            return Rc::clone(groups);
        }
        let range = log.boots.get(boot).map_or(0..0, |boot| boot.range.clone());
        let entries = log.entries.get(range.clone()).unwrap_or_default();
        let mut groups = metric.groups(entries.iter().map(|entry| &entry.record));
        for at in groups.iter_mut().flat_map(|group| &mut group.records) {
            *at += range.start;
        }
        let groups = Rc::new(groups);
        *self.kept.borrow_mut() = Some((key, Rc::clone(&groups)));
        groups
    }

    /// The group shown among `groups`.
    #[must_use]
    pub fn group_shown<'a>(&self, groups: &'a [Group]) -> Option<&'a Group> {
        groups
            .iter()
            .find(|group| Some(&group.key) == self.group.as_ref())
            .or(groups.first())
    }

    /// The records say something else now: make the groups again.
    pub fn forget(&self) {
        *self.kept.borrow_mut() = None;
    }

    /// How many of `group`'s counted records fell in each part of `extent`.
    #[must_use]
    pub fn course(&self, log: &Log, group: &Group, extent: (u64, u64)) -> Vec<usize> {
        let mut parts = vec![0; COURSE];
        let Some(metric) = &self.shown else {
            return parts;
        };
        let span = extent.1.saturating_sub(extent.0).max(1);
        for entry in group.records.iter().filter_map(|&at| log.entries.get(at)) {
            if !metric.filter.matches(&entry.record) {
                continue;
            }
            let at = u128::from(entry.time().saturating_sub(extent.0)) * COURSE as u128
                / u128::from(span);
            let at = usize::try_from(at).unwrap_or(COURSE).min(COURSE - 1);
            if let Some(part) = parts.get_mut(at) {
                *part += 1;
            }
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::{COURSE, Metrics};
    use crate::data::Log;
    use ferrix_lode_core::filter;
    use ferrix_lode_core::record::Record;

    fn log() -> Log {
        let record = |seq: u64, id: &str, message: &str, from: &str| {
            let mut record = Record::new(6, seq * 1_000_000, seq);
            record.seqnum = seq;
            record.push("SYSLOG_IDENTIFIER", id.as_bytes());
            record.push("MESSAGE", message.as_bytes());
            if !from.is_empty() {
                record.push("FG_STATUS", b"404");
                record.push("FG_FROM", from.as_bytes());
            }
            record
        };
        Log::new(vec![
            record(1, "access", "404 GET /.env", "192.0.2.0/24"),
            record(2, "access", "404 GET /.git/config", "192.0.2.0/24"),
            record(3, "access", "200 GET /", "192.0.2.0/24"),
            record(
                4,
                "sshdt",
                "login refused peer=192.0.2.9:1 user=\"root\"",
                "",
            ),
            record(5, "access", "404 GET /wp-login.php", "198.51.100.0/24"),
            record(
                6,
                "sshdt",
                "login accepted peer=198.51.100.3:1 user=\"root\"",
                "",
            ),
            record(7, "access", "200 GET /", "203.0.113.0/24"),
        ])
    }

    #[test]
    fn the_attackers_are_a_metric_like_any_other() {
        let log = log();
        let mut metrics = Metrics::new();
        assert_eq!(metrics.current().unwrap().name, "Attackers");
        let groups = metrics.groups(&log, 0);
        let keys: Vec<&str> = groups.iter().map(|group| group.key.as_str()).collect();
        // Who got in comes first; who only looked at the page is not there.
        assert_eq!(keys, ["198.51.100.0/24", "192.0.2.0/24"]);
        assert_eq!((groups[0].marked, groups[1].value), (1, 3));
        assert_eq!(groups[1].parts[0], ("looks for secrets".to_owned(), 2));
        assert_eq!(
            metrics
                .course(&log, &groups[1], (1_000_000, 7_000_000))
                .len(),
            COURSE
        );
        let total: usize = metrics
            .course(&log, &groups[1], (1_000_000, 7_000_000))
            .iter()
            .sum();
        assert_eq!(total, 3);
        // Logs finds the group's records by the metric's own query.
        let query = metrics.current().unwrap().query("192.0.2.0/24");
        let filter = filter::parse(&query).unwrap();
        let found: Vec<usize> = (0..log.entries.len())
            .filter(|&at| filter.matches(&log.entries[at].record))
            .collect();
        assert_eq!(found, groups[1].records);
        // The same groups are not made twice; another definition's are.
        assert!(std::rc::Rc::ptr_eq(&groups, &metrics.groups(&log, 0)));
        metrics.typed("\"Lines\" count by id");
        assert!(metrics.accept() && metrics.unsaved());
        assert_eq!(metrics.groups(&log, 0)[0].key, "access");
    }

    #[test]
    fn a_metric_is_typed_saved_changed_and_removed() {
        let dir = std::env::temp_dir().join(format!("lode-metrics-{}", std::process::id()));
        let path = dir.join("metrics.rules");
        let mut metrics = Metrics::default();
        assert_eq!(metrics.load(path.clone()), None);
        metrics.begin("priority <= err");
        assert_eq!(
            metrics.draft,
            "\"New metric\" count where priority <= err by id"
        );
        metrics.typed("\"Mine\" count wher");
        assert!(metrics.error.is_some() && metrics.save().starts_with("not saved"));
        metrics.typed("\"Mine\" count where message ~ /by a/ by host");
        assert_eq!(metrics.save(), "“Mine” saved");
        // A built-in one changed is one's own, and comes back when removed.
        assert!(metrics.pick_named("Attackers") && !metrics.is_own());
        let builtin = metrics.draft.clone();
        metrics.typed("\"Attackers\" count by client");
        assert_eq!(metrics.save(), "“Attackers” saved");
        let mut again = Metrics::default();
        assert_eq!(again.load(path.clone()), None);
        assert!(again.pick_named("Mine") && again.is_own() && !again.unsaved());
        assert!(again.pick_named("Attackers"));
        assert_eq!(again.draft, "\"Attackers\" count by client");
        assert_eq!(again.remove(), "“Attackers” removed");
        assert_eq!(again.draft, builtin);
        // A file that does not read is said, and left as it is.
        std::fs::write(&path, "metric \"x\" by\n").unwrap();
        let mut bad = Metrics::default();
        assert!(bad.load(path.clone()).unwrap().contains("line 1"));
        bad.begin("");
        let _ = bad.save();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "metric \"x\" by\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Data flow: reloading the tasks and events after a change, the cache of
//! values worked out from them (`Derived`, cleared by `invalidate`), and
//! pushing fresh data into the visible tab and Settings (`refresh`).

use crate::Ready;
use fortnight_app::top_bar::Tab;
use fortnight_app::views::day::{self, DayData, LogLine};
use fortnight_app::views::month::MonthData;
use fortnight_app::views::search::SearchData;
use fortnight_app::views::settings::{self, SettingsData};
use fortnight_app::views::week::WeekData;
use fortnight_core::domain::{Report, ReportKey, ReportKind};
use fortnight_core::report;
use fortnight_core::store::Store;
use jiff::Timestamp;
use std::collections::HashMap;

/// Values worked out from the tasks, events, reports and settings, kept
/// until `Ready::invalidate`.
#[derive(Default)]
pub(crate) struct Derived {
    /// Every version of a report, newest first.
    pub(super) versions: HashMap<ReportKey, Vec<Report>>,
    /// Whether a report has nothing to work from, and its facts' digest.
    pub(super) facts: HashMap<ReportKey, (bool, String)>,
    pub(super) recommended_today: Option<Vec<day::Recommended>>,
    logs: Option<Vec<LogLine>>,
}

impl Ready {
    pub(crate) fn reload_tasks(&mut self) {
        self.reload(None);
    }

    /// Only for edits that leave all previous event rows untouched.
    pub(super) fn reload_after_append(&mut self) {
        self.reload(self.last_data_version);
    }

    fn reload(&mut self, append_version: Option<i64>) {
        self.tasks_changed = true;
        self.invalidate();
        match self.store.list_tasks() {
            Ok(tasks) => self.tasks = tasks,
            Err(e) => {
                self.last_data_version = None;
                self.error = Some(e.to_string());
            }
        }
        let result = match append_version {
            Some(version) => self.store.refresh_after_append(&mut self.events, version),
            None => self
                .store
                .events_between(Timestamp::MIN, Timestamp::MAX)
                .map(|events| self.events = events),
        };
        if let Err(e) = result {
            // Retry a full read on the next sync, even after a failed deletion reload.
            self.last_data_version = None;
            self.error = Some(e.to_string());
        }
    }

    /// Forgets every derived value (tasks, events, reports or settings
    /// changed, or the minute ticked) and has the views refreshed.
    pub(crate) fn invalidate(&mut self) {
        self.derived = Derived::default();
        self.must_refresh = true;
    }

    /// Pushes fresh data into the visible tab (and Settings when open).
    pub(crate) fn refresh(&mut self) {
        let today = self.today();
        if today != self.last_today {
            self.new_day(today);
            self.derived = Derived::default();
        }
        self.must_refresh = false;
        match self.tab {
            Tab::Today => {
                let (recommended, recommending) = self.day_recommendations(today);
                let logs = self.logs();
                let day_loads =
                    report::day_loads(&self.tasks, self.week_of(self.selected), &self.settings);
                let load = report::column_load(&self.tasks, &[self.selected], &day_loads);
                self.day_view.load(DayData {
                    day: self.selected,
                    today,
                    tz: self.tz.clone(),
                    tasks: self.tasks.clone(),
                    week_start: self.settings.schedule.week_start,
                    recommended,
                    recommending,
                    logs,
                    recommend_overdue: self.settings.recommend_overdue,
                    load: Some(load),
                });
            }
            Tab::Week => {
                let week = self.week_of(self.selected);
                let panel = self.panel_data(week);
                let data = WeekData {
                    week,
                    today,
                    tasks: self.tasks.clone(),
                    working_days: self.settings.schedule.working_days.clone(),
                    loads: report::day_loads(&self.tasks, week, &self.settings),
                    panel,
                };
                self.week_data = Some(data.clone());
                self.week_view.load(data);
            }
            Tab::Month => {
                let summary_weeks = match self.store.ready_report_keys() {
                    Ok(keys) => keys
                        .into_iter()
                        .filter(|k| k.kind == ReportKind::Summary)
                        .map(|k| k.week_start)
                        .collect(),
                    Err(e) => {
                        self.error = Some(e.to_string());
                        Vec::new()
                    }
                };
                self.month_view.load(MonthData {
                    month: self.selected.first_of_month(),
                    today,
                    week_start: self.settings.schedule.week_start,
                    working_days: self.settings.schedule.working_days.clone(),
                    tasks: self.tasks.clone(),
                    summary_weeks,
                });
            }
        }

        if self.search_open {
            self.load_search(today);
        }

        if self.settings_open {
            self.settings_view.load(SettingsData {
                settings: self.settings.clone(),
                data_dir: self.data_dir.clone(),
                key_state: self.keys.key_state(settings::Which::Main),
                decision_key_state: self.keys.key_state(settings::Which::Decision),
                key_hosts: self.keys.hosts(),
                test_result: self.test_result.clone(),
                testing: self.testing,
                key_message: self.key_message.clone(),
                saving_key: self.saving_key,
                export_status: self.export_status.clone(),
                models: self.models.clone(),
                ollama: self.ollama.clone(),
            });
        }
    }

    pub(crate) fn load_search(&mut self, today: jiff::civil::Date) {
        let logs = self.logs();
        self.search_view.load(SearchData {
            tasks: self.tasks.clone(),
            logs,
            today,
            tz: self.tz.clone(),
        });
    }

    /// The free-standing log lines (day notes), each on its local date.
    fn logs(&mut self) -> Vec<LogLine> {
        if let Some(logs) = &self.derived.logs {
            return logs.clone();
        }
        let logs: Vec<LogLine> = self
            .events
            .iter()
            .filter(|e| e.task_id.is_none())
            .filter_map(|e| {
                Some(LogLine {
                    id: e.id,
                    date: self.tz.to_datetime(e.at).date(),
                    text: e.log_text()?.to_string(),
                })
            })
            .collect();
        self.derived.logs = Some(logs.clone());
        logs
    }
}

//! The task dialog (the Week tab's `+`, or a click on a card): opening it
//! for a new task or an edit, and its messages (form edits, save, delete,
//! close). The dialog's state is `TaskDialog`, a field of `Ready`.

use crate::{Message, Ready, TaskDialog};
use fortnight_app::views::{day, task_form};
use fortnight_core::domain::{TaskId, TaskStatus};
use iced::Task;
use iced::widget::operation;
use jiff::civil::Date;

impl Ready {
    /// Opens the task dialog for a new task on `day` and focuses its title.
    pub(crate) fn open_new_task(&mut self, day: Date) -> Task<Message> {
        self.date_picker = None;
        let mut form =
            task_form::EditForm::for_new_task(day, &self.tasks, self.settings.schedule.week_start);
        if self.settings.due_on_added_day {
            form.due = Some(day);
        }
        self.dialog = Some(TaskDialog {
            day: Some(day),
            form,
            task: None,
        });
        operation::focus(task_form::DIALOG_TITLE_ID)
    }

    /// Opens the task dialog to edit task `id`.
    pub(crate) fn open_edit(&mut self, id: TaskId) -> Task<Message> {
        self.date_picker = None;
        if let Some(task) = self.task(id) {
            self.dialog = Some(TaskDialog {
                day: task.day(),
                form: task_form::open_form(task, &self.tasks, self.settings.schedule.week_start),
                task: Some(id),
            });
            return crate::unfocus();
        }
        Task::none()
    }

    /// A message from the task dialog: a form edit, `Save` (add or save,
    /// then close; it stays open if the store refuses), `Delete` (move the
    /// task to Deleted) or `Close`.
    pub(crate) fn dialog_message(&mut self, message: day::Message) -> Task<Message> {
        let today = self.today();
        let Some(dialog) = self.dialog.as_mut() else {
            return Task::none();
        };
        if dialog.form.handle(&message, today) {
            // The dialog is drawn from its form directly.
            self.local = true;
            return dialog
                .form
                .take_focus()
                .map_or_else(Task::none, iced::widget::operation::focus);
        }
        match (message, dialog.task) {
            (day::Message::Save, None) => {
                let day = dialog.day.unwrap_or(today);
                match dialog.form.new_task(day) {
                    Ok(new) => {
                        if self.add_task(new) {
                            self.dialog = None;
                        }
                    }
                    Err(e) => dialog.form.error = Some(e),
                }
            }
            (day::Message::Save, Some(id)) => {
                let Some(task) = self.tasks.iter().find(|t| t.id == id).cloned() else {
                    dialog.form.error = Some(
                        "This task was deleted elsewhere. Copy your edits before closing.".into(),
                    );
                    return Task::none();
                };
                match dialog.form.apply(&task) {
                    Ok(updated) => {
                        if updated == task || self.update_task(&updated) {
                            self.dialog = None;
                        }
                    }
                    Err(e) => dialog.form.error = Some(e),
                }
            }
            (day::Message::Delete, Some(id)) => {
                self.dialog = None;
                self.set_status(id, TaskStatus::Dropped);
            }
            (day::Message::Close, _) => self.dialog = None,
            (day::Message::OpenLink(url), _) => {
                return self.day_action(day::Action::OpenLink(url));
            }
            _ => {}
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fortnight_core::{datadir, domain::NewTask, sqlite::SqliteStore, store::Store};

    #[test]
    fn external_changes_preserve_a_moved_draft_and_undo_of_a_later_add() {
        use crate::{Shortcut, Tab};
        let dir = std::env::temp_dir().join(format!(
            "fortnight-move-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        let mut app = Ready::open_in(dir.clone()).unwrap();
        app.tab = Tab::Today;
        app.settings_open = false;
        app.search_open = false;
        let mut task = app
            .store
            .add_task(NewTask {
                title: "Before".into(),
                ..NewTask::default()
            })
            .unwrap();
        app.reload_tasks();
        app.refresh();
        app.day_view.update(day::Message::Expand(task.id));
        app.day_view.update(day::Message::EditTitle("After".into()));
        let other = SqliteStore::open(&datadir::db_path(&dir)).unwrap();
        task.planned_for = Some(app.today().tomorrow().unwrap());
        other.update_task(&task).unwrap();
        assert!(app.sync_external_changes());
        app.refresh();
        assert_eq!(app.dialog.as_ref().unwrap().form.title, "After");
        let _ = app.dialog_message(day::Message::Save);
        let saved = other.get_task(task.id).unwrap().unwrap();
        assert_eq!(saved.title, "After");
        assert_eq!(saved.planned_for, task.planned_for);

        other.add_log(None, "External note").unwrap();
        assert!(app.add_task(NewTask {
            title: "Undo this".into(),
            ..NewTask::default()
        }));
        let _ = app.shortcut(Shortcut::Undo);
        assert_eq!(other.list_tasks().unwrap(), vec![saved]);
        drop(other);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_keeps_the_draft_when_another_process_removed_the_task() {
        let dir = std::env::temp_dir().join(format!(
            "fortnight-dialog-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        let mut app = Ready::open_in(dir.clone()).unwrap();
        let task = app
            .store
            .add_task(NewTask {
                title: "Draft".into(),
                ..NewTask::default()
            })
            .unwrap();
        app.reload_tasks();
        let _ = app.open_edit(task.id);
        let _ = app.dialog_message(day::Message::EditTitle("Keep my draft".into()));

        let other = SqliteStore::open(&datadir::db_path(&dir)).unwrap();
        other.delete_task(task.id).unwrap();
        assert!(app.sync_external_changes());
        let _ = app.dialog_message(day::Message::Save);
        let form = &app.dialog.as_ref().unwrap().form;
        assert_eq!(form.title, "Keep my draft");
        assert!(form.error.is_some());
        assert!(other.list_tasks().unwrap().is_empty());
        drop(other);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

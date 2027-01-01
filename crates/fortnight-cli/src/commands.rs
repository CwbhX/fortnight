//! The commands, as functions over a `&dyn Store` and a writer, so tests can
//! use an in-memory store and a mock LLM. Nothing here reads the process
//! environment, stdin or the clock.

use crate::args::{EditArgs, ListArgs};
use crate::error::{CliError, CliResult, ErrorKind};
use crate::llm_setup::LlmHandle;
use fortnight_core::domain::{
    MAX_PRIORITY, Report, ReportKind, ReportStatus, Settings, Task, TaskId, TaskStatus, WeekRef,
    next_occurrence,
};
use fortnight_core::export::{self, ExportFormat};
use fortnight_core::llm::{ChatEvent, ChatResponse, LlmError};
use fortnight_core::parse;
use fortnight_core::report::{self, Prepared};
use fortnight_core::store::Store;
use fortnight_core::week;
use futures_util::StreamExt;
use jiff::Timestamp;
use jiff::ZonedDateTime;
use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use std::cmp::{Ordering, Reverse};
use std::io::Write;
use std::path::Path;

// ---------------------------------------------------------------- time

/// "Now" for a run. A `--today` override means the end of that day, so that
/// whatever is due by then counts as due.
pub fn now_for(today: Option<Date>, tz: TimeZone) -> CliResult<ZonedDateTime> {
    match today {
        None => Ok(Timestamp::now().to_zoned_datetime(tz)),
        Some(d) => d
            .to_datetime(Time::constant(23, 59, 59, 0))
            .to_zoned_datetime(tz)
            .map_err(|e| CliError::failure(e.to_string())),
    }
}

// ----------------------------------------------------------------- add

fn format_task_summary(verb: &str, task: &Task) -> String {
    let mut extras = Vec::new();
    if let Some(d) = task.planned_for {
        extras.push(format!("on {d}"));
    }
    if let Some(d) = task.due_on {
        extras.push(format!("due {d}"));
    }
    if let Some(r) = task.recurrence {
        extras.push(format!("↻{}", r.as_str()));
    }
    if let Some(p) = &task.project {
        extras.push(format!("#{p}"));
    }
    if let Some(m) = task.estimate_minutes {
        extras.push(format!("~{}", parse::format_estimate(m)));
    }
    if task.priority > 0 {
        extras.push("!".repeat(usize::from(task.priority)));
    }
    if task.private {
        extras.push("private".into());
    }
    if extras.is_empty() {
        format!("{verb} {}: {}", task.id, task.title)
    } else {
        format!("{verb} {}: {} ({})", task.id, task.title, extras.join(", "))
    }
}

/// `add`: parses the quick-add words and stores the task. A date in the
/// words is the day you plan to do it; without one the task is undated.
pub fn add(
    store: &dyn Store,
    words: &[String],
    private: bool,
    today: Date,
    out: &mut dyn Write,
) -> CliResult<()> {
    let settings = store.load_settings()?;
    let Some(mut new) = parse::quick_add_task(&words.join(" "), today, None) else {
        return Err(CliError::usage(
            "the task needs a title (only a date, project, estimate or priority was given)",
        ));
    };
    if private {
        new.private = true;
    }
    if settings.due_on_added_day && new.due_on.is_none() {
        new.due_on = new.planned_for;
    }
    let task = store.add_task(new)?;
    writeln!(out, "{}", format_task_summary("Added", &task))?;
    Ok(())
}

// ---------------------------------------------------------------- list

/// The tasks `list` shows, in order: overdue first (by deadline), then by
/// planned day, then undated. Within a day, higher priority first, then
/// manual order. `--today` is the Today tab's list (planned for today,
/// carried over or with no planned day) plus overdue tasks; with `--all` it
/// adds closed tasks planned for today and undated tasks completed today
/// in the local time zone.
pub fn select_tasks(
    tasks: &[Task],
    opts: &ListArgs,
    now: &ZonedDateTime,
    week_start: Weekday,
) -> Vec<Task> {
    let today = now.date();
    let this_week = week::week_containing(today, week_start);
    let project_filter = opts.project.as_deref().map(|raw| {
        let trimmed = raw.trim();
        trimmed
            .strip_prefix('#')
            .unwrap_or(trimmed)
            .trim()
            .to_lowercase()
    });
    let mut shown: Vec<Task> = tasks
        .iter()
        .filter(|t| opts.all || t.status.is_open())
        .filter(|t| {
            project_filter.as_deref().is_none_or(|want| {
                t.project
                    .as_deref()
                    .is_some_and(|p| p.trim().to_lowercase() == want)
            })
        })
        .filter(|t| {
            if opts.week {
                t.is_overdue(today) || t.day().is_some_and(|d| this_week.contains(d))
            } else if opts.today {
                if t.status.is_open() {
                    t.on_today_list(today) || t.is_overdue(today)
                } else {
                    // As in Today, a completed inbox task has no planned
                    // day, so it appears on its local completion date.
                    t.day() == Some(today)
                        || (t.is_done()
                            && t.day().is_none()
                            && t.completed_at
                                .is_some_and(|at| now.time_zone().to_datetime(at).date() == today))
                }
            } else {
                true
            }
        })
        .cloned()
        .collect();
    let group = |t: &Task| -> (u8, Option<Date>) {
        if t.is_overdue(today) {
            (0, t.due_on)
        } else if let Some(d) = t.day() {
            (1, Some(d))
        } else {
            (2, None)
        }
    };
    shown.sort_by(|a, b| {
        group(a)
            .cmp(&group(b))
            .then_with(|| Reverse(a.priority).cmp(&Reverse(b.priority)))
            .then_with(|| {
                a.position
                    .partial_cmp(&b.position)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    shown
}

fn status_mark(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Todo => "[ ]",
        TaskStatus::Doing => "[~]",
        TaskStatus::Done => "[x]",
        TaskStatus::Dropped => "[-]",
    }
}

/// Aligned plain-text table: id, status mark, title (with recurrence and
/// privacy markers when set), project, planned day, due, estimate, priority.
pub fn format_list(tasks: &[Task]) -> String {
    if tasks.is_empty() {
        return "No tasks.\n".to_string();
    }
    let mut rows: Vec<[String; 8]> = vec![[
        "ID".into(),
        "ST".into(),
        "TITLE".into(),
        "PROJECT".into(),
        "DAY".into(),
        "DUE".into(),
        "EST".into(),
        "PRI".into(),
    ]];
    for t in tasks {
        let mut title = t.title.clone();
        if let Some(r) = t.recurrence {
            title.push_str(&format!(" ↻{}", r.as_str()));
        }
        if t.private {
            title.push_str(" (private)");
        }
        rows.push([
            t.id.to_string(),
            status_mark(t.status).to_string(),
            title,
            t.project.clone().unwrap_or_default(),
            t.day().map(|d| d.to_string()).unwrap_or_default(),
            t.due_on.map(|d| d.to_string()).unwrap_or_default(),
            t.estimate_minutes
                .map(parse::format_estimate)
                .unwrap_or_default(),
            "!".repeat(usize::from(t.priority)),
        ]);
    }
    let mut widths = [0usize; 8];
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in &rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            line.push_str(cell);
            let pad = widths[i] - cell.chars().count();
            line.extend(std::iter::repeat_n(' ', pad + 2));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `list`.
pub fn list(
    store: &dyn Store,
    opts: &ListArgs,
    now: &ZonedDateTime,
    out: &mut dyn Write,
) -> CliResult<()> {
    let settings = store.load_settings()?;
    let tasks = store.list_tasks()?;
    let shown = select_tasks(&tasks, opts, now, settings.schedule.week_start);
    out.write_all(format_list(&shown).as_bytes())?;
    Ok(())
}

// -------------------------------------------------- done, delete, edit, log

/// `done`: sets each task done (or todo with `undo`). When marking an open
/// recurring task done, spawns its next occurrence unless an equivalent open
/// occurrence already exists. Carries on past a missing id and reports them
/// all at the end.
pub fn done(
    store: &dyn Store,
    ids: &[TaskId],
    undo: bool,
    today: Date,
    out: &mut dyn Write,
) -> CliResult<()> {
    let status = if undo {
        TaskStatus::Todo
    } else {
        TaskStatus::Done
    };
    let mut failures = Vec::new();
    for &id in ids {
        let before = match store.get_task(id) {
            Ok(Some(task)) => task,
            Ok(None) => {
                failures.push(format!("task {id} not found"));
                continue;
            }
            Err(e) => {
                failures.push(e.to_string());
                continue;
            }
        };
        if let Err(e) = store.set_status(id, status) {
            failures.push(e.to_string());
            continue;
        }
        writeln!(
            out,
            "{} {}: {}",
            if undo { "Reopened" } else { "Done" },
            before.id,
            before.title
        )?;
        if !undo
            && before.status.is_open()
            && let Some(next) = next_occurrence(&before, today)
        {
            match store.list_tasks() {
                Ok(existing) => {
                    let already_exists = existing.iter().any(|t| t.matches_occurrence(&next));
                    if !already_exists {
                        match store.add_task(next) {
                            Ok(spawned) => {
                                if let Some(d) = spawned.planned_for {
                                    writeln!(
                                        out,
                                        "Next occurrence #{} planned for {d}",
                                        spawned.id
                                    )?;
                                } else {
                                    writeln!(out, "Next occurrence #{}", spawned.id)?;
                                }
                            }
                            Err(e) => failures.push(e.to_string()),
                        }
                    }
                }
                Err(e) => failures.push(e.to_string()),
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(CliError::failure(failures.join("\n")))
    }
}

/// `delete`: moves each task to `Dropped`, or permanently deletes it with
/// `forever`. Carries on past a missing id and reports them all at the end.
pub fn delete(
    store: &dyn Store,
    ids: &[TaskId],
    forever: bool,
    out: &mut dyn Write,
) -> CliResult<()> {
    let mut failures = Vec::new();
    for &id in ids {
        if forever {
            match store.delete_task(id) {
                Ok(deleted) => {
                    writeln!(out, "Deleted {}: {}", deleted.task.id, deleted.task.title)?;
                }
                Err(e) => failures.push(e.to_string()),
            }
        } else {
            let result = store
                .set_status(id, TaskStatus::Dropped)
                .and_then(|()| store.get_task(id));
            match result {
                Ok(Some(task)) => writeln!(out, "Dropped {}: {}", task.id, task.title)?,
                Ok(None) => failures.push(format!("task {id} not found")),
                Err(e) => failures.push(e.to_string()),
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(CliError::failure(failures.join("\n")))
    }
}

/// Parses a single date argument (`YYYY-MM-DD`, `today`, `tomorrow`, weekday,
/// `+3d`, `+2w`, `nov 20`, etc.) relative to `today`.
pub fn parse_date_arg(s: &str, today: Date) -> CliResult<Date> {
    let trimmed = s.trim();
    if let Ok(d) = trimmed.parse::<Date>() {
        return Ok(d);
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if matches!(tokens.len(), 1 | 2) {
        let parsed = parse::parse_quick_add(trimmed, today);
        let single_date_only = parsed.title.is_empty()
            && parsed.project.is_none()
            && parsed.due_on.is_none()
            && parsed.recurrence.is_none()
            && parsed.estimate_minutes.is_none()
            && parsed.priority == 0;
        let not_two_separate_dates = tokens.len() == 1
            || (parse::parse_quick_add(tokens[0], today).day.is_none()
                && parse::parse_quick_add(tokens[1], today).day.is_none());
        if let Some(d) = parsed.day
            && single_date_only
            && not_two_separate_dates
        {
            return Ok(d);
        }
    }
    Err(CliError::usage(format!(
        "'{s}' is not a date. Use YYYY-MM-DD, today, tomorrow, a weekday, +3d, or 'nov 20'."
    )))
}

/// `edit`: updates the specified fields on an existing task.
pub fn edit(store: &dyn Store, opts: &EditArgs, today: Date, out: &mut dyn Write) -> CliResult<()> {
    let title = match &opts.title {
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() {
                return Err(CliError::usage("the task title cannot be empty"));
            }
            Some(t.to_string())
        }
        None => None,
    };
    let project = match &opts.project {
        Some(raw) => {
            let p = raw.trim();
            let p = p.strip_prefix('#').unwrap_or(p).trim();
            if p.is_empty() {
                return Err(CliError::usage(
                    "project name cannot be empty (use --clear-project to clear it)",
                ));
            }
            Some(p.to_string())
        }
        None => None,
    };
    let due = opts
        .due
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    let planned = opts
        .planned
        .as_deref()
        .map(|s| parse_date_arg(s, today))
        .transpose()?;
    if let Some(p) = opts.priority
        && p > MAX_PRIORITY
    {
        return Err(CliError::usage(format!(
            "priority must be between 0 and {MAX_PRIORITY}, got {p}"
        )));
    }

    let Some(mut task) = store.get_task(opts.id)? else {
        return Err(CliError::failure(format!("task {} not found", opts.id)));
    };

    if let Some(t) = title {
        task.title = t;
    }
    if let Some(p) = project {
        task.project = Some(p);
    } else if opts.clear_project {
        task.project = None;
    }
    if let Some(d) = due {
        task.due_on = Some(d);
    } else if opts.clear_due {
        task.due_on = None;
    }
    if let Some(d) = planned {
        task.planned_for = Some(d);
    } else if opts.clear_planned {
        task.planned_for = None;
    }
    if let Some(m) = opts.estimate {
        task.estimate_minutes = Some(m);
    } else if opts.clear_estimate {
        task.estimate_minutes = None;
    }
    if let Some(p) = opts.priority {
        task.priority = p;
    }
    if opts.private {
        task.private = true;
    } else if opts.no_private {
        task.private = false;
    }
    if let Some(r) = opts.repeat {
        task.recurrence = Some(r);
    } else if opts.clear_repeat {
        task.recurrence = None;
    }

    store.update_task(&task)?;
    writeln!(out, "{}", format_task_summary("Updated", &task))?;
    Ok(())
}

/// `log`: a note for today (a free-standing log line, which the Today tab
/// shows as its Notes), or a log line on `task` if given.
pub fn log(
    store: &dyn Store,
    task: Option<TaskId>,
    words: &[String],
    out: &mut dyn Write,
) -> CliResult<()> {
    let text = words.join(" ");
    if text.trim().is_empty() {
        return Err(CliError::usage("the log line is empty"));
    }
    store.add_log(task, text.trim())?;
    match task {
        Some(id) => writeln!(out, "Logged on task {id}.")?,
        None => writeln!(out, "Logged.")?,
    }
    Ok(())
}

// -------------------------------------------------------------- reports

/// `this`, `last`, or a date (any day of the week wanted).
pub fn parse_week_arg(arg: &str, today: Date, week_start: Weekday) -> CliResult<WeekRef> {
    let this = week::week_containing(today, week_start);
    match arg.trim().to_ascii_lowercase().as_str() {
        "this" => Ok(this),
        "last" => Ok(this.prev()),
        other => other
            .parse::<Date>()
            .map(|d| week::week_containing(d, week_start))
            .map_err(|_| {
                CliError::usage(format!(
                    "'{arg}' is not a week. Use this, last or a date such as 2026-11-16."
                ))
            }),
    }
}

/// The week a report command works on. With no argument: the plan is for
/// this week (recommendations are about today, so `plan` never passes
/// one); the summary is for the latest week whose summary is due (as the
/// app decides), falling back to this week.
pub fn resolve_week(
    kind: ReportKind,
    arg: Option<&str>,
    now: &ZonedDateTime,
    settings: &Settings,
) -> CliResult<WeekRef> {
    let week_start = settings.schedule.week_start;
    if let Some(arg) = arg {
        return parse_week_arg(arg, now.date(), week_start);
    }
    let this = week::week_containing(now.date(), week_start);
    if kind == ReportKind::Summary {
        let due = week::due_reports(now, &settings.schedule, &[]);
        if let Some(job) = due.iter().find(|j| j.kind == ReportKind::Summary) {
            return Ok(job.week);
        }
    }
    Ok(this)
}

/// The request for this report, or `None` when its facts are empty
/// (nothing to summarise or recommend), so the model isn't called and
/// nothing is stored.
fn prepare(
    store: &dyn Store,
    kind: ReportKind,
    week: WeekRef,
    now: &ZonedDateTime,
    settings: &Settings,
) -> CliResult<Option<Prepared>> {
    let tasks = store.list_tasks()?;
    let events = store.events_between(Timestamp::MIN, Timestamp::MAX)?;
    let today = now.date();
    let tz = now.time_zone();
    Ok(match kind {
        ReportKind::Summary => {
            let facts = report::summary_facts(&tasks, &events, week, today, tz);
            (!report::summary_is_empty(&facts))
                .then(|| report::prepare_summary(&tasks, &events, week, today, tz, settings))
        }
        ReportKind::Plan => {
            let facts = report::plan_facts(&tasks, &events, week, today, settings);
            (!report::plan_is_empty(&facts))
                .then(|| report::prepare_plan(&tasks, &events, week, today, settings))
        }
    })
}

/// Why a report was skipped (`prepare` gave `None`).
fn nothing_to(kind: ReportKind) -> &'static str {
    match kind {
        ReportKind::Summary => "nothing to summarise",
        ReportKind::Plan => "nothing to recommend",
    }
}

fn facts_markdown(
    store: &dyn Store,
    kind: ReportKind,
    week: WeekRef,
    now: &ZonedDateTime,
    settings: &Settings,
) -> CliResult<String> {
    let tasks = store.list_tasks()?;
    let events = store.events_between(Timestamp::MIN, Timestamp::MAX)?;
    let today = now.date();
    Ok(match kind {
        ReportKind::Summary => report::summary_facts_markdown(&report::summary_facts(
            &tasks,
            &events,
            week,
            today,
            now.time_zone(),
        )),
        ReportKind::Plan => {
            report::plan_facts_markdown(&report::plan_facts(&tasks, &events, week, today, settings))
        }
    })
}

/// Calls the model with streaming, writes the text to `out` as it arrives,
/// and stores the result (`Ready`, or `Failed` with the error). Returns the
/// stored report; a model failure is a `Failed` report, not an `Err`.
pub async fn generate_report(
    store: &dyn Store,
    prepared: Prepared,
    llm: &LlmHandle,
    out: &mut dyn Write,
) -> CliResult<Report> {
    // Recommended tasks go to the decision model, if any, falling back to
    // the main endpoint.
    let route = llm.route(prepared.kind);
    let mut stream = route.client().chat_stream(prepared.request.clone());
    let mut text = String::new();
    let mut model = None;
    let mut failure = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(ChatEvent::Delta(d)) => {
                // A closed pipe must not stop the report from being stored.
                let _ = out.write_all(d.as_bytes()).and_then(|()| out.flush());
                text.push_str(&d);
            }
            Ok(ChatEvent::Done { model: m }) => {
                model = Some(m);
                break;
            }
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    drop(stream);
    if !text.is_empty() && !text.ends_with('\n') {
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
    }
    let result = match (failure, model) {
        (Some(e), _) => Err(e),
        (None, Some(model)) => Ok(ChatResponse { text, model }),
        (None, None) => Err(LlmError::Truncated),
    };
    let (requested_model, host) = route.answered_by();
    Ok(report::finish(
        store,
        prepared,
        result,
        &requested_model,
        host,
    )?)
}

/// `summary` and `plan`. `make_client` is only called when the model is
/// needed (never with `facts_only`, nor when there is nothing to report);
/// its argument says whether the run makes recommendations (and so needs
/// the decision model).
pub async fn report_command(
    store: &dyn Store,
    kind: ReportKind,
    week_arg: Option<&str>,
    facts_only: bool,
    now: &ZonedDateTime,
    make_client: &dyn Fn(bool) -> CliResult<LlmHandle>,
    out: &mut dyn Write,
) -> CliResult<()> {
    let settings = store.load_settings()?;
    let week = resolve_week(kind, week_arg, now, &settings)?;
    if facts_only {
        let md = facts_markdown(store, kind, week, now, &settings)?;
        out.write_all(md.as_bytes())?;
        if !md.ends_with('\n') {
            writeln!(out)?;
        }
        return Ok(());
    }
    let Some(prepared) = prepare(store, kind, week, now, &settings)? else {
        match kind {
            ReportKind::Summary => {
                writeln!(out, "Nothing to summarise for the week of {}.", week.start)?
            }
            ReportKind::Plan => writeln!(out, "Nothing to recommend for today.")?,
        }
        return Ok(());
    };
    let llm = make_client(kind == ReportKind::Plan)?;
    // The plan arrives as JSON: print it as a list once it is complete.
    let stored = match kind {
        ReportKind::Summary => generate_report(store, prepared, &llm, out).await?,
        ReportKind::Plan => {
            let stored = generate_report(store, prepared, &llm, &mut std::io::sink()).await?;
            if let Some(text) = stored.text() {
                let today = now.date();
                let eligible: Vec<Task> = store
                    .list_tasks()?
                    .into_iter()
                    .filter(|t| {
                        t.status.is_open()
                            && !t.private
                            && if t.is_overdue(today) {
                                settings.recommend_overdue
                            } else {
                                t.on_today_list(today)
                            }
                    })
                    .collect();
                let md = report::recommendations_markdown(text, &eligible);
                out.write_all(md.as_bytes())?;
                if !md.ends_with('\n') {
                    writeln!(out)?;
                }
            }
            stored
        }
    };
    match stored.status {
        ReportStatus::Ready => Ok(()),
        ReportStatus::Failed => Err(CliError::failure(
            stored.error.unwrap_or_else(|| "the report failed".into()),
        )),
    }
}

/// `run-due`: generates whatever is due (`week::due_reports`: the week's
/// summary, from 16:00 on its last working day) and isn't up to date
/// (`report::is_stale`): made for the first time, or again when its tasks
/// have changed or the last attempt failed, but never over an edited one.
/// Prints one line per report. A due report with nothing in it is skipped.
/// All as the app does.
/// `make_client`'s argument says whether a recommendations report is to be
/// made (none is scheduled now, so always `false`).
pub async fn run_due(
    store: &dyn Store,
    now: &ZonedDateTime,
    make_client: &dyn Fn(bool) -> CliResult<LlmHandle>,
    out: &mut dyn Write,
) -> CliResult<()> {
    let settings = store.load_settings()?;
    let stale = |job: &week::ReportJob, prepared: &Prepared| -> CliResult<bool> {
        let versions = store.list_reports(job.kind, job.week.start)?;
        let digest = &prepared.digest_json;
        Ok(report::is_stale(job.kind, &versions, digest, None, false))
    };
    let mut work = Vec::new();
    let mut skipped = false;
    for job in week::due_reports(now, &settings.schedule, &[]) {
        match prepare(store, job.kind, job.week, now, &settings)? {
            Some(prepared) if stale(&job, &prepared)? => work.push((job, prepared)),
            Some(_) => {}
            None => {
                skipped = true;
                writeln!(
                    out,
                    "{} {}: {}",
                    job.kind.as_str(),
                    job.week.start,
                    nothing_to(job.kind)
                )?
            }
        }
    }
    if work.is_empty() {
        if !skipped {
            writeln!(out, "Nothing is due.")?;
        }
        return Ok(());
    }
    let uses_decision = work.iter().any(|(job, _)| job.kind == ReportKind::Plan);
    let llm = match make_client(uses_decision) {
        Ok(llm) => llm,
        // PLAN.md 8: with no LLM configured nothing fails; the facts are
        // there in the app and through `summary --facts`.
        Err(e) if e.kind == ErrorKind::NotConfigured => {
            writeln!(
                out,
                "{} due. No LLM endpoint is configured, so nothing was generated.",
                work.len()
            )?;
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let total = work.len();
    let mut failed = 0;
    for (job, prepared) in work {
        // The app may have generated it meanwhile.
        if !stale(&job, &prepared)? {
            writeln!(
                out,
                "{} {}: already ready",
                job.kind.as_str(),
                job.week.start
            )?;
            continue;
        }
        let stored = generate_report(store, prepared, &llm, &mut std::io::sink()).await?;
        match stored.status {
            ReportStatus::Ready => writeln!(
                out,
                "{} {}: ready (report {})",
                job.kind.as_str(),
                job.week.start,
                stored.id
            )?,
            ReportStatus::Failed => {
                failed += 1;
                writeln!(
                    out,
                    "{} {}: FAILED: {}",
                    job.kind.as_str(),
                    job.week.start,
                    stored.error.as_deref().unwrap_or("unknown error")
                )?;
            }
        }
    }
    if failed == 0 {
        Ok(())
    } else {
        Err(CliError::failure(format!(
            "{failed} of {total} reports failed"
        )))
    }
}

// --------------------------------------------------------------- export

/// `export`: everything, to `dest` or to `out`. `now` gives the export's
/// date and the time zone of the Markdown's dates and times.
pub fn export(
    store: &fortnight_core::sqlite::SqliteStore,
    format: ExportFormat,
    now: &ZonedDateTime,
    dest: Option<&Path>,
    out: &mut dyn Write,
) -> CliResult<()> {
    let snapshot = store.export_snapshot()?;
    let text = export::export_all(
        format,
        &snapshot.tasks,
        &snapshot.events,
        &snapshot.reports,
        now.date(),
        now.time_zone(),
    );
    match dest {
        Some(path) => std::fs::write(path, text)
            .map_err(|e| CliError::failure(format!("cannot write {}: {e}", path.display()))),
        None => {
            out.write_all(text.as_bytes())?;
            if !text.ends_with('\n') {
                writeln!(out)?;
            }
            Ok(())
        }
    }
}

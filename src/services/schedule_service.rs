//! Scheduled tasks: parsing and describing schedules, creating and editing
//! jobs, and deciding what happens to a job after it ran.
//!
//! All schedules are in the server's local time zone (or the zone configured
//! for the `time` tool). Weekdays use standard cron numbering (0/7 = Sunday,
//! 1 = Monday); they are stored as names because the `cron` crate counts from
//! Sunday = 1.

use crate::storage::{ScheduledJob, Storage};
use crate::tools::time_format::{parse_tz, resolve_configured_tz};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use cron::Schedule;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::Notify;
use uuid::Uuid;

/// `ScheduledJob::schedule_tz` of schedules in server-local time.
pub const TZ_LOCAL: &str = "local";
/// `ScheduledJob::schedule_tz` of old schedules still expressed in UTC.
pub const TZ_UTC: &str = "utc";

/// Upper bound of active jobs, whoever creates them.
pub const MAX_ACTIVE_JOBS: usize = 100;

const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const DAY_NAMES: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const LOCAL_FORMAT: &str = "%Y-%m-%dT%H:%M";

/// When a task runs, in the form the apps edit. Times are server-local.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Repeat {
    /// `at`: `YYYY-MM-DDTHH:MM`.
    Once { at: String },
    Hourly { minute: u32 },
    /// `time`: `HH:MM`.
    Daily { time: String },
    /// `days`: `mon` … `sun`.
    Weekly { days: Vec<String>, time: String },
    Monthly { day: u32, time: String },
    /// Any other 5-field cron expression.
    Cron { expr: String },
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Ok,
    /// The user pressed Stop.
    Stopped,
    /// Could not start this time.
    Skipped(String),
    Failed(String),
    /// Can never work again (e.g. its conversation was deleted).
    Fatal(String),
}

fn is_recurring(schedule: Option<&str>) -> bool {
    schedule.map(str::trim).is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("once"))
}

fn day_number(token: &str) -> Option<usize> {
    if let Ok(n) = token.parse::<usize>() {
        return (n <= 7).then_some(n);
    }
    let lower = token.to_ascii_lowercase();
    DAYS.iter()
        .zip(DAY_NAMES)
        .position(|(short, long)| lower == *short || lower == long.to_ascii_lowercase())
}

/// Rewrite a day-of-week field to a list of day names.
fn normalize_dow(field: &str) -> Result<String> {
    if field == "*" || field == "?" {
        return Ok("*".to_string());
    }
    let bad = || anyhow!("Invalid day of week '{field}': use 0-7 (0 and 7 are Sunday) or names like mon,fri");
    let mut on = [false; 7];
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<usize>().ok().filter(|s| *s > 0).ok_or_else(bad)?),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (0, 6)
        } else if let Some((a, b)) = range.split_once('-') {
            let a = day_number(a).ok_or_else(bad)?;
            let b = day_number(b).ok_or_else(bad)?;
            // `fri-sun` wraps around the end of the week.
            (a, if b < a { b + 7 } else { b })
        } else {
            let d = day_number(range).ok_or_else(bad)?;
            (d, d)
        };
        for d in (from..=to).step_by(step) {
            on[d % 7] = true;
        }
    }
    if on.iter().all(|d| *d) {
        return Ok("*".to_string());
    }
    // Monday first, the way people read a week.
    Ok((1..=7).map(|d| d % 7).filter(|d| on[*d]).map(|d| DAYS[d]).collect::<Vec<_>>().join(","))
}

/// Bring a cron expression to the stored form: single spaces, day names.
/// Accepts 5 fields (`min hour dom month dow`) or 6 (leading seconds).
fn normalize_cron(s: &str) -> Result<String> {
    let mut parts: Vec<String> = s.split_whitespace().map(str::to_string).collect();
    if !(5..=6).contains(&parts.len()) {
        bail!("Invalid schedule: expected 5-field cron (min hour day-of-month month day-of-week) or 'once'");
    }
    let dow = parts.len() - 1;
    parts[dow] = normalize_dow(&parts[dow])?;
    if parts.len() == 6 && parts[0] == "0" {
        parts.remove(0);
    }
    Ok(parts.join(" "))
}

/// The day-of-week field contains digits.
fn has_numeric_dow(s: &str) -> bool {
    s.split_whitespace().last().is_some_and(|f| {
        f.split(',').any(|p| p.split('/').next().unwrap_or(p).chars().any(|c| c.is_ascii_digit()))
    })
}

fn compile(schedule: &str) -> Result<Schedule> {
    let normalized = normalize_cron(schedule)?;
    let full =
        if normalized.split(' ').count() == 5 { format!("0 {normalized}") } else { normalized };
    Schedule::from_str(&full).map_err(|e| {
        anyhow!("Invalid schedule: expected 5-field cron (min hour day-of-month month day-of-week). Details: {e}")
    })
}

/// First run of `schedule` after `after_utc_secs`, with the schedule read in
/// time zone `tz`. Times skipped by a clock change are skipped; a time that
/// occurs twice runs once.
pub fn next_run_from_cron(schedule: &str, tz: Tz, after_utc_secs: i64) -> Result<i64> {
    let sched = compile(schedule)?;
    let after = DateTime::from_timestamp(after_utc_secs, 0).unwrap_or_else(Utc::now).with_timezone(&tz);
    sched
        .after(&after)
        .find(|at| {
            !matches!(tz.from_local_datetime(&at.naive_local()),
                LocalResult::Ambiguous(_, second) if second == *at)
        })
        .map(|at| at.timestamp())
        .ok_or_else(|| anyhow!("This schedule never runs"))
}

/// Server-local wall time → UTC seconds.
fn local_to_utc(naive: NaiveDateTime, tz: Tz) -> Result<i64> {
    tz.from_local_datetime(&naive)
        .earliest()
        .map(|t| t.timestamp())
        .ok_or_else(|| anyhow!("{} does not exist: the clocks change then", naive.format("%Y-%m-%d %H:%M")))
}

/// Parse run_at: relative ("in 30 minutes"), ISO 8601 with an offset, a Unix
/// timestamp, or a date and time without offset (server-local).
pub fn parse_run_at(s: &str, tz: Tz) -> Result<i64> {
    let s = s.trim();
    if s.is_empty() {
        bail!("run_at cannot be empty");
    }
    let lower = s.to_lowercase();
    if let Some(rest) = lower.strip_prefix("in ") {
        let (num_str, unit) = rest
            .trim()
            .split_once(|c: char| c.is_whitespace() || c == '_')
            .ok_or_else(|| anyhow!("Invalid relative time: expected e.g. 'in 30 minutes'"))?;
        let num: i64 = num_str.parse().context("Invalid number in relative time")?;
        let dur = match unit.trim().trim_end_matches('s') {
            "minute" => Duration::try_minutes(num),
            "hour" => Duration::try_hours(num),
            "day" => Duration::try_days(num),
            "week" => Duration::try_weeks(num),
            _ => bail!("Unknown unit: use minute(s), hour(s), day(s), week(s)"),
        };
        return dur
            .and_then(|d| Utc::now().checked_add_signed(d))
            .map(|t| t.timestamp())
            .ok_or_else(|| anyhow!("Relative time is too large"));
    }
    if let Ok(ts) = s.parse::<i64>()
        && ts > 0
    {
        return Ok(ts);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.timestamp());
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", LOCAL_FORMAT] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, format) {
            return local_to_utc(dt, tz);
        }
    }
    bail!("Invalid run_at: use relative (e.g. 'in 30 minutes') or ISO 8601 / Unix timestamp")
}

fn parse_time(time: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(time.trim(), "%H:%M").map_err(|_| anyhow!("Invalid time '{time}': use HH:MM"))
}

impl Repeat {
    /// The cron expression to store; `None` for a one-time task.
    fn to_cron(&self) -> Result<Option<String>> {
        let hm = |time: &str| parse_time(time).map(|t| t.format("%-M %-H").to_string());
        let cron = match self {
            Repeat::Once { .. } => return Ok(None),
            Repeat::Hourly { minute } if *minute < 60 => format!("{minute} * * * *"),
            Repeat::Hourly { .. } => bail!("Minute must be 0-59"),
            Repeat::Daily { time } => format!("{} * * *", hm(time)?),
            Repeat::Weekly { days, time } => {
                if days.is_empty() {
                    bail!("Choose at least one day of the week");
                }
                format!("{} * * {}", hm(time)?, days.join(","))
            }
            Repeat::Monthly { day, time } if (1..=31).contains(day) => format!("{} {day} * *", hm(time)?),
            Repeat::Monthly { .. } => bail!("Day of the month must be 1-31"),
            Repeat::Cron { expr } => expr.clone(),
        };
        compile(&cron)?;
        normalize_cron(&cron).map(Some)
    }

    fn from_cron(schedule: &str) -> Repeat {
        let custom = || Repeat::Cron { expr: schedule.trim().to_string() };
        let Ok(normalized) = normalize_cron(schedule) else { return custom() };
        let f: Vec<&str> = normalized.split(' ').collect();
        let [min, hour, dom, "*", dow] = f[..] else { return custom() };
        let Ok(minute) = min.parse::<u32>() else { return custom() };
        if hour == "*" && dom == "*" && dow == "*" {
            return Repeat::Hourly { minute };
        }
        let Ok(hour) = hour.parse::<u32>() else { return custom() };
        let time = format!("{hour:02}:{minute:02}");
        match (dom, dow) {
            ("*", "*") => Repeat::Daily { time },
            ("*", days) => Repeat::Weekly { days: days.split(',').map(str::to_string).collect(), time },
            (day, "*") => day.parse().map_or_else(|_| custom(), |day| Repeat::Monthly { day, time }),
            _ => custom(),
        }
    }

    /// "Every Monday at 09:00".
    fn describe(&self) -> String {
        match self {
            Repeat::Once { .. } => "Once".to_string(),
            Repeat::Hourly { minute } => format!("Every hour at :{minute:02}"),
            Repeat::Daily { time } => format!("Every day at {time}"),
            Repeat::Weekly { days, time } => {
                let short: Vec<&str> = days.iter().map(String::as_str).collect();
                if short == ["mon", "tue", "wed", "thu", "fri"] {
                    return format!("Weekdays at {time}");
                }
                if short == ["sat", "sun"] {
                    return format!("Weekends at {time}");
                }
                let names: Vec<&str> = short.iter().filter_map(|d| day_number(d)).map(|d| DAY_NAMES[d]).collect();
                let list = match names.split_last() {
                    Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
                    _ => names.join(""),
                };
                format!("Every {list} at {time}")
            }
            Repeat::Monthly { day, time } => format!("Monthly on day {day} at {time}"),
            Repeat::Cron { expr } => format!("Custom: {expr}"),
        }
    }

    /// The same moments expressed in local time instead of UTC, using the
    /// offset in force at `reference`. `None` when that isn't possible.
    fn utc_to_local(&self, tz: Tz, reference: DateTime<Utc>) -> Option<Repeat> {
        let shift = |time: &str| -> Option<(i64, String)> {
            let utc = reference.date_naive().and_time(parse_time(time).ok()?).and_utc();
            let local = utc.with_timezone(&tz).naive_local();
            let days = (local.date() - utc.date_naive()).num_days();
            Some((days, local.format("%H:%M").to_string()))
        };
        match self {
            Repeat::Hourly { minute } => {
                let (_, time) = shift(&format!("00:{minute:02}"))?;
                Some(Repeat::Hourly { minute: time[3..].parse().ok()? })
            }
            Repeat::Daily { time } => Some(Repeat::Daily { time: shift(time)?.1 }),
            Repeat::Weekly { days, time } => {
                let (offset, time) = shift(time)?;
                let days = days
                    .iter()
                    .map(|d| Some(DAYS[(day_number(d)? as i64 + offset).rem_euclid(7) as usize].to_string()))
                    .collect::<Option<Vec<_>>>()?;
                Some(Repeat::Weekly { days, time })
            }
            Repeat::Monthly { day, time } => match shift(time)? {
                (0, time) => Some(Repeat::Monthly { day: *day, time }),
                _ => None,
            },
            Repeat::Once { .. } | Repeat::Cron { .. } => None,
        }
    }
}

/// Parameters for scheduling a new task from chat.
pub struct ScheduleTaskRequest {
    pub conversation_id: Option<Uuid>,
    pub message: String,
    pub run_at: String,
    pub schedule: Option<String>,
    pub profile_name: Option<String>,
    pub title: Option<String>,
    pub new_conversation: bool,
}

/// A task as edited in the apps.
#[derive(Debug, Clone, Deserialize)]
pub struct TaskInput {
    #[serde(default)]
    pub title: Option<String>,
    pub prompt: String,
    pub repeat: Repeat,
    #[serde(default)]
    pub profile: Option<String>,
    /// Continue this conversation; `None` starts a new one for each run.
    #[serde(default)]
    pub conversation_id: Option<String>,
}

/// Why a task could not be changed.
#[derive(Debug)]
pub enum TaskError {
    NotFound,
    /// The task is running right now.
    Running,
    Invalid(String),
    Internal(anyhow::Error),
}

impl From<rusqlite::Error> for TaskError {
    fn from(e: rusqlite::Error) -> Self {
        TaskError::Internal(e.into())
    }
}

fn invalid(e: impl std::fmt::Display) -> TaskError {
    TaskError::Invalid(e.to_string())
}

pub struct ScheduleService {
    storage: Arc<Storage>,
    tz: Tz,
    wake: Notify,
}

impl ScheduleService {
    /// `timezone`: `"local"` for the system zone, or an IANA name.
    pub fn new(storage: Arc<Storage>, timezone: &str) -> Self {
        let tz = parse_tz(&resolve_configured_tz(timezone)).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Scheduled tasks: falling back to UTC");
            Tz::UTC
        });
        Self { storage, tz, wake: Notify::new() }
    }

    pub fn timezone(&self) -> Tz {
        self.tz
    }

    /// Completes when a task should be looked at without waiting for the
    /// next scheduler tick.
    pub async fn woken(&self) {
        self.wake.notified().await;
    }

    fn job_tz(&self, job: &ScheduledJob) -> Tz {
        if job.schedule_tz == TZ_UTC { Tz::UTC } else { self.tz }
    }

    pub fn repeat_of(&self, job: &ScheduledJob) -> Repeat {
        match job.schedule.as_deref().filter(|s| is_recurring(Some(s))) {
            Some(s) if job.schedule_tz == TZ_UTC => Repeat::Cron { expr: s.to_string() },
            Some(s) => Repeat::from_cron(s),
            None => Repeat::Once { at: self.local_iso(job.run_at_utc_secs) },
        }
    }

    pub fn describe(&self, job: &ScheduledJob) -> String {
        let text = self.repeat_of(job).describe();
        if is_recurring(job.schedule.as_deref()) && job.schedule_tz == TZ_UTC {
            format!("{text} (UTC)")
        } else {
            text
        }
    }

    /// `YYYY-MM-DDTHH:MM` in server-local time.
    pub fn local_iso(&self, utc_secs: i64) -> String {
        DateTime::from_timestamp(utc_secs, 0)
            .map(|t| t.with_timezone(&self.tz).format(LOCAL_FORMAT).to_string())
            .unwrap_or_default()
    }

    /// "Tomorrow at 09:00", in server-local time.
    pub fn friendly_time(&self, utc_secs: i64, now_utc_secs: i64) -> String {
        let local = |t| DateTime::from_timestamp(t, 0).map(|d| d.with_timezone(&self.tz).naive_local());
        let (Some(at), Some(now)) = (local(utc_secs), local(now_utc_secs)) else {
            return String::new();
        };
        let day = match (at.date() - now.date()).num_days() {
            0 => "Today".to_string(),
            1 => "Tomorrow".to_string(),
            -1 => "Yesterday".to_string(),
            _ if at.year() == now.year() => at.format("%a %-d %b").to_string(),
            _ => at.format("%a %-d %b %Y").to_string(),
        };
        format!("{day} at {}", at.format("%H:%M"))
    }

    /// Create a job from chat. When `new_conversation` is true every run gets
    /// a fresh conversation.
    pub async fn schedule_task(&self, req: ScheduleTaskRequest) -> Result<ScheduledJob> {
        let schedule = if is_recurring(req.schedule.as_deref()) {
            let s = req.schedule.unwrap_or_default();
            next_run_from_cron(&s, self.tz, Utc::now().timestamp())?;
            Some(normalize_cron(&s)?)
        } else {
            None
        };
        let run_at_utc_secs = parse_run_at(&req.run_at, self.tz)?;
        let now = Utc::now().timestamp();
        let job = ScheduledJob {
            id: Uuid::new_v4().to_string(),
            conversation_id: req.conversation_id.filter(|_| !req.new_conversation).map(|u| u.to_string()),
            run_at_utc_secs,
            message: req.message,
            profile_name: req.profile_name,
            title: req.title,
            status: "pending".to_string(),
            created_at_utc_secs: now,
            updated_at_utc_secs: now,
            schedule,
            schedule_tz: TZ_LOCAL.to_string(),
            ..ScheduledJob::default()
        };
        self.storage.insert_scheduled_job(&job).context("Failed to insert scheduled job")?;
        self.wake.notify_one();
        Ok(job)
    }

    /// Cancel (delete) a scheduled job by id. Returns true if the job existed and was removed.
    pub async fn cancel_scheduled_task(&self, job_id: &str) -> Result<bool> {
        self.storage.delete_scheduled_job(job_id).context("Failed to delete scheduled job")
    }

    // ── Editing from the apps ───────────────────────────────────────────────

    /// Fill `job` from `input`. The next run is only recomputed when the
    /// timing changed or the task is no longer active.
    fn apply(&self, job: &mut ScheduledJob, input: TaskInput, is_new: bool) -> Result<(), TaskError> {
        let prompt = input.prompt.trim();
        if prompt.is_empty() {
            return Err(invalid("Describe what Luna should do"));
        }
        if let Some(id) = input.conversation_id.as_deref()
            && self.storage.conversation_title(id)?.is_none()
        {
            return Err(invalid("That conversation no longer exists"));
        }
        let now = Utc::now().timestamp();
        if is_new || job.status != "pending" || self.repeat_of(job) != input.repeat {
            let schedule = input.repeat.to_cron().map_err(invalid)?;
            job.run_at_utc_secs = match (&input.repeat, &schedule) {
                (Repeat::Once { at }, _) => {
                    let naive = NaiveDateTime::parse_from_str(at.trim(), LOCAL_FORMAT)
                        .map_err(|_| invalid("Choose a date and time"))?;
                    let at = local_to_utc(naive, self.tz).map_err(invalid)?;
                    if at <= now {
                        return Err(invalid("That time is in the past"));
                    }
                    at
                }
                (_, Some(s)) => next_run_from_cron(s, self.tz, now).map_err(invalid)?,
                (_, None) => return Err(invalid("Choose when the task runs")),
            };
            job.schedule = schedule;
            job.schedule_tz = TZ_LOCAL.to_string();
            job.status = "pending".to_string();
        }
        job.message = prompt.to_string();
        job.title = input.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        job.profile_name = input.profile.filter(|p| !p.is_empty());
        job.conversation_id = input.conversation_id;
        job.updated_at_utc_secs = now;
        Ok(())
    }

    fn job(&self, id: &str) -> Result<ScheduledJob, TaskError> {
        self.storage.get_scheduled_job(id)?.ok_or(TaskError::NotFound)
    }

    pub fn create(&self, input: TaskInput) -> Result<ScheduledJob, TaskError> {
        if self.storage.list_scheduled_jobs(Some("pending"), MAX_ACTIVE_JOBS)?.len() >= MAX_ACTIVE_JOBS {
            return Err(invalid(format!("There are already {MAX_ACTIVE_JOBS} active tasks; delete some first")));
        }
        let mut job = ScheduledJob {
            id: Uuid::new_v4().to_string(),
            created_at_utc_secs: Utc::now().timestamp(),
            ..ScheduledJob::default()
        };
        self.apply(&mut job, input, true)?;
        self.storage.insert_scheduled_job(&job)?;
        self.wake.notify_one();
        Ok(job)
    }

    pub fn update(&self, id: &str, input: TaskInput) -> Result<ScheduledJob, TaskError> {
        let mut job = self.job(id)?;
        self.apply(&mut job, input, false)?;
        self.save(&job)?;
        Ok(job)
    }

    /// Save an edited job unless it is running.
    fn save(&self, job: &ScheduledJob) -> Result<(), TaskError> {
        if !self.storage.update_scheduled_job(job)? {
            return Err(TaskError::Running);
        }
        self.wake.notify_one();
        Ok(())
    }

    /// Allowed while running: the current run finishes, later ones wait.
    pub fn pause(&self, id: &str) -> Result<ScheduledJob, TaskError> {
        if !self.storage.set_scheduled_job_paused(id, true, Utc::now().timestamp())? {
            return Err(TaskError::NotFound);
        }
        self.job(id)
    }

    /// Resume a paused task, or restart one that failed for good. Runs missed
    /// while it was paused are not made up.
    pub fn resume(&self, id: &str) -> Result<ScheduledJob, TaskError> {
        let mut job = self.job(id)?;
        let now = Utc::now().timestamp();
        if job.status == "running" {
            self.storage.set_scheduled_job_paused(id, false, now)?;
            return self.job(id);
        }
        if job.run_at_utc_secs <= now || job.status != "pending" {
            match job.schedule.as_deref().filter(|s| is_recurring(Some(s))) {
                Some(s) => job.run_at_utc_secs = next_run_from_cron(s, self.job_tz(&job), now).map_err(invalid)?,
                None if job.run_at_utc_secs <= now => {
                    return Err(invalid("Its time has passed. Choose a new time, or run it now."));
                }
                None => {}
            }
        }
        job.status = "pending".to_string();
        job.paused = false;
        job.updated_at_utc_secs = now;
        self.save(&job)?;
        Ok(job)
    }

    /// Run as soon as possible, also when paused or finished.
    pub fn run_now(&self, id: &str) -> Result<ScheduledJob, TaskError> {
        let job = self.job(id)?;
        if !self.storage.request_scheduled_job_run(id, Utc::now().timestamp())? {
            return Err(TaskError::Running);
        }
        self.wake.notify_one();
        Ok(ScheduledJob { status: "pending".into(), run_now: true, ..job })
    }

    pub fn delete(&self, id: &str) -> Result<(), TaskError> {
        if self.storage.delete_scheduled_job(id)? { Ok(()) } else { Err(TaskError::NotFound) }
    }

    // ── After a run ─────────────────────────────────────────────────────────

    /// Record how a run ended. Repeating tasks are armed again whatever the
    /// outcome, unless they can never work again.
    pub fn finish(&self, id: &str, outcome: RunOutcome) -> Result<()> {
        // Re-read: the task may have been paused or deleted meanwhile.
        let Some(job) = self.storage.get_scheduled_job(id)? else {
            return Ok(());
        };
        let now = Utc::now().timestamp();
        let (last_status, mut error, fatal) = match outcome {
            RunOutcome::Ok => ("ok", None, false),
            RunOutcome::Stopped => ("stopped", None, false),
            RunOutcome::Skipped(e) => ("skipped", Some(e), false),
            RunOutcome::Failed(e) => ("failed", Some(e), false),
            RunOutcome::Fatal(e) => ("failed", Some(e), true),
        };
        let mut status = if matches!(last_status, "ok" | "stopped") { "completed" } else { "failed" };
        let mut run_at = job.run_at_utc_secs;
        if !fatal && let Some(s) = job.schedule.as_deref().filter(|s| is_recurring(Some(s))) {
            // Still in the future after "run now": keep the planned run.
            let next = if run_at > now { Ok(run_at) } else { next_run_from_cron(s, self.job_tz(&job), now) };
            match next {
                Ok(next) => {
                    run_at = next;
                    status = "pending";
                }
                Err(e) => {
                    status = "failed";
                    error = Some(format!("Could not plan the next run: {e}"));
                }
            }
        }
        self.storage
            .finish_scheduled_job(id, now, status, run_at, last_status, error.as_deref())
            .context("failed to record the run")
    }

    /// Convert schedules stored by older versions, which were read in UTC and
    /// with weekdays off by one, to server-local time. Tasks keep running at
    /// the moments they ran until now, on the weekday that was meant.
    pub fn migrate_legacy(&self) -> Result<usize> {
        let mut changed = 0;
        for mut job in self.storage.list_scheduled_jobs(None, 10_000)? {
            if job.schedule_tz != TZ_UTC {
                continue;
            }
            if let Some(old) = job.schedule.clone().filter(|s| is_recurring(Some(s))) {
                let Ok(fixed) = normalize_cron(&old) else { continue };
                if has_numeric_dow(&old) {
                    // The planned run is on the wrong day: move it to the
                    // first right one from there.
                    match next_run_from_cron(&fixed, Tz::UTC, job.run_at_utc_secs - 1) {
                        Ok(at) => job.run_at_utc_secs = at,
                        Err(_) => continue,
                    }
                }
                let reference = DateTime::from_timestamp(job.run_at_utc_secs, 0).unwrap_or_else(Utc::now);
                let local = Repeat::from_cron(&fixed)
                    .utc_to_local(self.tz, reference)
                    .and_then(|r| r.to_cron().ok().flatten());
                if local.is_none() && fixed == old {
                    continue; // stays in UTC, nothing to fix
                }
                if local.is_some() {
                    job.schedule_tz = TZ_LOCAL.to_string();
                }
                job.schedule = Some(local.unwrap_or(fixed));
                tracing::info!(job_id = %job.id, %old, new = ?job.schedule, tz = %job.schedule_tz,
                    "Scheduled task converted to local time");
            } else {
                job.schedule_tz = TZ_LOCAL.to_string();
            }
            if self.storage.update_scheduled_job(&job)? {
                changed += 1;
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite_storage_simple::SqliteSettings;

    fn warsaw() -> Tz {
        chrono_tz::Europe::Warsaw
    }

    fn ts(rfc3339: &str) -> i64 {
        DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp()
    }

    fn next(cron: &str, after: &str) -> String {
        let at = next_run_from_cron(cron, warsaw(), ts(after)).unwrap();
        DateTime::from_timestamp(at, 0).unwrap().with_timezone(&warsaw()).format("%a %Y-%m-%d %H:%M %Z").to_string()
    }

    struct Env {
        svc: ScheduleService,
        path: std::path::PathBuf,
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn env() -> Env {
        let path = std::env::temp_dir().join(format!("luna_sched_{}.db", Uuid::new_v4().simple()));
        let storage = Arc::new(Storage::new_with_settings(&path, SqliteSettings::default()).unwrap());
        Env { svc: ScheduleService::new(storage, "Europe/Warsaw"), path }
    }

    fn input(repeat: Repeat) -> TaskInput {
        TaskInput { title: None, prompt: "do it".into(), repeat, profile: None, conversation_id: None }
    }

    fn daily() -> Repeat {
        Repeat::Daily { time: "09:00".into() }
    }

    fn insert_legacy(e: &Env, schedule: &str, run_at: &str) -> ScheduledJob {
        let job = ScheduledJob {
            id: Uuid::new_v4().to_string(),
            message: "old".into(),
            status: "pending".into(),
            run_at_utc_secs: ts(run_at),
            schedule: Some(schedule.into()),
            schedule_tz: TZ_UTC.into(),
            ..ScheduledJob::default()
        };
        e.svc.storage.insert_scheduled_job(&job).unwrap();
        job
    }

    #[test]
    fn weekdays_use_standard_cron_numbers() {
        let sat = "2026-12-26T12:00:00Z";
        assert_eq!(next("0 9 * * 1", sat), "Mon 2026-12-28 09:00 CET");
        assert_eq!(next("0 9 * * 0", sat), "Sun 2026-12-27 09:00 CET");
        assert_eq!(next("0 9 * * 7", sat), "Sun 2026-12-27 09:00 CET");
        assert_eq!(next("0 9 * * mon", sat), "Mon 2026-12-28 09:00 CET");
        assert_eq!(normalize_cron("0 9 * * 1-5").unwrap(), "0 9 * * mon,tue,wed,thu,fri");
        assert_eq!(normalize_cron("0 9 * * fri-sun").unwrap(), "0 9 * * fri,sat,sun");
        assert_eq!(normalize_cron("0  9 * * 0-6").unwrap(), "0 9 * * *");
        assert_eq!(normalize_cron("0 0 9 * * 1").unwrap(), "0 9 * * mon");
        for bad in ["0 9 * * 8", "0 9 * * foo", "0 9 * *", "0 25 * * *", "0 9 * * 1/0"] {
            assert!(compile(bad).is_err(), "{bad}");
        }
        assert!(next_run_from_cron("0 9 30 2 *", warsaw(), ts(sat)).is_err());
    }

    #[test]
    fn local_time_survives_clock_changes() {
        // Spring forward on 2026-03-29, back on 2026-10-25.
        assert_eq!(next("0 9 * * *", "2026-03-28T08:30:00Z"), "Sun 2026-03-29 09:00 CEST");
        assert_eq!(next("30 2 * * *", "2026-03-28T12:00:00Z"), "Mon 2026-03-30 02:30 CEST");
        assert_eq!(next("30 2 * * *", "2026-10-24T12:00:00Z"), "Sun 2026-10-25 02:30 CEST");
        // 02:30 comes round again an hour later: not a second run.
        assert_eq!(next("30 2 * * *", "2026-10-25T00:31:00Z"), "Mon 2026-10-26 02:30 CET");
        // An hourly task misses one run that night, during the repeated hour.
        assert_eq!(next("0 * * * *", "2026-10-25T00:30:00Z"), "Sun 2026-10-25 03:00 CET");
    }

    #[test]
    fn repeats_round_trip_and_read_well() {
        let w = |days: &[&str]| Repeat::Weekly { days: days.iter().map(|d| d.to_string()).collect(), time: "09:05".into() };
        for (repeat, cron, text) in [
            (Repeat::Hourly { minute: 5 }, "5 * * * *", "Every hour at :05"),
            (daily(), "0 9 * * *", "Every day at 09:00"),
            (w(&["mon"]), "5 9 * * mon", "Every Monday at 09:05"),
            (w(&["mon", "wed", "fri"]), "5 9 * * mon,wed,fri", "Every Monday, Wednesday and Friday at 09:05"),
            (w(&["mon", "tue", "wed", "thu", "fri"]), "5 9 * * mon,tue,wed,thu,fri", "Weekdays at 09:05"),
            (w(&["sat", "sun"]), "5 9 * * sat,sun", "Weekends at 09:05"),
            (Repeat::Monthly { day: 15, time: "18:00".into() }, "0 18 15 * *", "Monthly on day 15 at 18:00"),
            (Repeat::Cron { expr: "*/10 8-16 * * *".into() }, "*/10 8-16 * * *", "Custom: */10 8-16 * * *"),
        ] {
            assert_eq!(repeat.to_cron().unwrap().as_deref(), Some(cron));
            assert_eq!(Repeat::from_cron(cron), repeat);
            assert_eq!(repeat.describe(), text);
        }
        for bad in [
            Repeat::Hourly { minute: 60 },
            Repeat::Daily { time: "24:00".into() },
            Repeat::Monthly { day: 0, time: "09:00".into() },
            w(&[]),
            w(&["noday"]),
        ] {
            assert!(bad.to_cron().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn run_at_without_offset_is_local() {
        assert_eq!(parse_run_at("2026-07-01 09:00:00", warsaw()).unwrap(), ts("2026-07-01T07:00:00Z"));
        assert_eq!(parse_run_at("2026-07-01T09:00", warsaw()).unwrap(), ts("2026-07-01T07:00:00Z"));
        assert_eq!(parse_run_at("2026-07-01T09:00:00Z", warsaw()).unwrap(), ts("2026-07-01T09:00:00Z"));
        assert!(parse_run_at("2026-03-29 02:30", warsaw()).is_err(), "skipped by the clock change");
        assert!(parse_run_at("in 9999999999999999 weeks", warsaw()).is_err());
        assert!(parse_run_at("soon", warsaw()).is_err());
    }

    #[test]
    fn friendly_times() {
        let e = env();
        let now = ts("2026-12-26T22:30:00Z"); // 23:30 in Warsaw
        assert_eq!(e.svc.friendly_time(ts("2026-12-26T23:30:00Z"), now), "Tomorrow at 00:30");
        assert_eq!(e.svc.friendly_time(ts("2026-12-26T08:00:00Z"), now), "Today at 09:00");
        assert_eq!(e.svc.friendly_time(ts("2026-12-30T08:00:00Z"), now), "Wed 30 Dec at 09:00");
        assert_eq!(e.svc.friendly_time(ts("2027-01-04T08:00:00Z"), now), "Mon 4 Jan 2027 at 09:00");
    }

    #[test]
    fn legacy_jobs_keep_their_moment_and_get_the_right_weekday() {
        let e = env();
        // "Monday 08:00 UTC", planned for Sunday by the off-by-one bug.
        let weekly = insert_legacy(&e, "0 8 * * 1", "2027-01-03T08:00:00Z");
        // Crosses midnight: 23:30 UTC Friday is 00:30 Saturday in Warsaw.
        let late = insert_legacy(&e, "30 23 * * fri", "2027-01-01T23:30:00Z");
        let summer = insert_legacy(&e, "0 7 * * *", "2027-07-01T07:00:00Z");
        let custom = insert_legacy(&e, "*/10 8-16 * * *", "2027-01-01T08:00:00Z");
        assert_eq!(e.svc.migrate_legacy().unwrap(), 3);

        let get = |j: &ScheduledJob| e.svc.storage.get_scheduled_job(&j.id).unwrap().unwrap();
        let weekly = get(&weekly);
        assert_eq!(e.svc.describe(&weekly), "Every Monday at 09:00");
        assert_eq!(weekly.run_at_utc_secs, ts("2027-01-04T08:00:00Z"));
        assert_eq!(e.svc.describe(&get(&late)), "Every Saturday at 00:30");
        assert_eq!(get(&late).run_at_utc_secs, late.run_at_utc_secs);
        assert_eq!(e.svc.describe(&get(&summer)), "Every day at 09:00");
        assert_eq!(e.svc.describe(&get(&custom)), "Custom: */10 8-16 * * * (UTC)");
        assert_eq!(e.svc.migrate_legacy().unwrap(), 0, "runs once");
    }

    #[test]
    fn repeating_tasks_survive_every_outcome() {
        let e = env();
        for (outcome, last) in [
            (RunOutcome::Ok, "ok"),
            (RunOutcome::Stopped, "stopped"),
            (RunOutcome::Skipped("busy".into()), "skipped"),
            (RunOutcome::Failed("boom".into()), "failed"),
        ] {
            let now = Utc::now().timestamp();
            let job = e.svc.create(input(daily())).unwrap();
            let st = &e.svc.storage;
            st.update_scheduled_job(&ScheduledJob { run_at_utc_secs: now - 5, ..job.clone() }).unwrap();
            assert!(st.set_scheduled_job_running(&job.id, now).unwrap());
            e.svc.finish(&job.id, outcome).unwrap();
            let job = st.get_scheduled_job(&job.id).unwrap().unwrap();
            assert_eq!(job.status, "pending");
            assert!(job.run_at_utc_secs > now);
            assert_eq!(job.last_run_status.as_deref(), Some(last));
            assert!(job.last_run_at_utc_secs.is_some());
        }
        let dead = e.svc.create(input(daily())).unwrap();
        e.svc.finish(&dead.id, RunOutcome::Fatal("gone".into())).unwrap();
        let dead = e.svc.job(&dead.id).unwrap();
        assert_eq!((dead.status.as_str(), dead.error_message.as_deref()), ("failed", Some("gone")));
        assert_eq!(e.svc.resume(&dead.id).unwrap().status, "pending");
    }

    #[test]
    fn one_time_tasks_finish() {
        let e = env();
        let at = e.svc.local_iso(Utc::now().timestamp() + 3600);
        let once = e.svc.create(input(Repeat::Once { at: at.clone() })).unwrap();
        assert_eq!(e.svc.repeat_of(&once), Repeat::Once { at });
        e.svc.finish(&once.id, RunOutcome::Ok).unwrap();
        assert_eq!(e.svc.job(&once.id).unwrap().status, "completed");

        let past = input(Repeat::Once { at: "2020-01-01T09:00".into() });
        assert!(matches!(e.svc.create(past), Err(TaskError::Invalid(m)) if m.contains("past")));
        assert!(e.svc.finish("deleted-meanwhile", RunOutcome::Ok).is_ok());
    }

    #[test]
    fn pause_resume_and_run_now() {
        let e = env();
        let st = &e.svc.storage;
        let now = Utc::now().timestamp();
        let job = e.svc.create(input(daily())).unwrap();
        st.update_scheduled_job(&ScheduledJob { run_at_utc_secs: now - 5, ..job.clone() }).unwrap();
        assert_eq!(st.get_due_scheduled_jobs(now, 10).unwrap().len(), 1);

        assert!(e.svc.pause(&job.id).unwrap().paused);
        assert!(st.get_due_scheduled_jobs(now, 10).unwrap().is_empty());

        // Run now works while paused, and leaves the task paused.
        e.svc.run_now(&job.id).unwrap();
        assert_eq!(st.get_due_scheduled_jobs(now, 10).unwrap().len(), 1);
        assert!(st.set_scheduled_job_running(&job.id, now).unwrap());
        assert!(matches!(e.svc.run_now(&job.id), Err(TaskError::Running)));
        assert!(matches!(e.svc.update(&job.id, input(daily())), Err(TaskError::Running)));
        e.svc.finish(&job.id, RunOutcome::Ok).unwrap();
        let after = e.svc.job(&job.id).unwrap();
        assert!(after.paused && !after.run_now && after.run_at_utc_secs > now);

        // Missed runs are not made up when resuming.
        st.update_scheduled_job(&ScheduledJob { run_at_utc_secs: now - 5, ..after }).unwrap();
        let resumed = e.svc.resume(&job.id).unwrap();
        assert!(!resumed.paused && resumed.run_at_utc_secs > now);

        assert!(matches!(e.svc.pause("nope"), Err(TaskError::NotFound)));
        e.svc.delete(&job.id).unwrap();
        assert!(matches!(e.svc.delete(&job.id), Err(TaskError::NotFound)));
    }

    #[test]
    fn editing_text_keeps_the_planned_run() {
        let e = env();
        let job = e.svc.create(input(daily())).unwrap();
        let planned = job.run_at_utc_secs + 86_400 * 7;
        e.svc.storage.update_scheduled_job(&ScheduledJob { run_at_utc_secs: planned, ..job.clone() }).unwrap();
        let mut edit = input(daily());
        edit.title = Some(" Digest ".into());
        let edited = e.svc.update(&job.id, edit).unwrap();
        assert_eq!((edited.title.as_deref(), edited.run_at_utc_secs), (Some("Digest"), planned));
        let moved = e.svc.update(&job.id, input(Repeat::Hourly { minute: 0 })).unwrap();
        assert!(moved.run_at_utc_secs < planned);
        let mut missing = input(daily());
        missing.conversation_id = Some(Uuid::new_v4().to_string());
        assert!(matches!(e.svc.update(&job.id, missing), Err(TaskError::Invalid(_))));
    }
}

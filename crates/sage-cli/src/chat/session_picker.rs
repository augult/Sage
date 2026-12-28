//! The sessions to go on with, newest first, as a list to pick from.
use super::picker::{self, Choice, Entry, List};
use super::*;
use std::io;

fn activity_order(a: &SessionMeta, b: &SessionMeta) -> std::cmp::Ordering {
    a.updated
        .cmp(&b.updated)
        .then_with(|| a.created.cmp(&b.created))
        .then_with(|| a.id.cmp(&b.id))
}

pub(super) fn latest_in_folder<'a>(all: &'a [SessionMeta], cwd: &Path) -> Option<&'a SessionMeta> {
    all.iter()
        .filter(|m| m.why_closed.is_none() && Path::new(&m.cwd) == cwd)
        .max_by(|a, b| activity_order(a, b))
}

#[derive(Clone, Copy)]
struct Calendar {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
}
impl Calendar {
    fn number(self) -> i64 {
        // Gregorian day ordinal. Compare date fields instead of 24-hour durations (DST).
        let y = self.year - i64::from(self.month <= 2);
        let yoe = y.rem_euclid(400);
        let mp = if self.month > 2 {
            self.month - 3
        } else {
            self.month + 9
        };
        y.div_euclid(400) * 146_097 + 365 * yoe + yoe / 4 - yoe / 100
            + i64::from((153 * mp + 2) / 5 + self.day - 1)
    }
    fn utc(stamp: u64) -> Self {
        let s = stamp / 1_000;
        let (year, month, day) = sage_core::util::civil_date(s);
        Self {
            year,
            month,
            day,
            hour: ((s / 3_600) % 24) as u32,
            minute: ((s / 60) % 60) as u32,
        }
    }
}

#[cfg(windows)]
fn calendar(stamp: u64) -> Option<Calendar> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
    };
    // FILETIME counts 100ns since 1601; Unix milliseconds start in 1970.
    let ticks = stamp
        .checked_mul(10_000)?
        .checked_add(116_444_736_000_000_000)?;
    let input = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all buffers are initialized and owned here. A null zone selects the OS local zone.
    if unsafe { FileTimeToSystemTime(&input, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) } == 0
    {
        return None;
    }
    Some(Calendar {
        year: local.wYear.into(),
        month: local.wMonth.into(),
        day: local.wDay.into(),
        hour: local.wHour.into(),
        minute: local.wMinute.into(),
    })
}
#[cfg(unix)]
fn calendar(stamp: u64) -> Option<Calendar> {
    let second = libc::time_t::try_from(stamp / 1_000).ok()?;
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes into our own buffer and returns null on overflow.
    if unsafe { libc::localtime_r(&second, time.as_mut_ptr()) }.is_null() {
        return None;
    }
    let time = unsafe { time.assume_init() };
    Some(Calendar {
        year: i64::from(time.tm_year) + 1900,
        month: (time.tm_mon + 1) as u32,
        day: time.tm_mday as u32,
        hour: time.tm_hour as u32,
        minute: time.tm_min as u32,
    })
}
#[cfg(not(any(windows, unix)))]
fn calendar(_stamp: u64) -> Option<Calendar> {
    None
}

fn local(stamp: u64) -> Calendar {
    calendar(stamp).unwrap_or_else(|| Calendar::utc(stamp))
}

/// When a session was last active: the time today, else the day.
fn when(stamp: u64, now: Calendar) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = local(stamp);
    match now.number() - date.number() {
        ..=0 => format!("{:02}:{:02}", date.hour, date.minute),
        1 => "yesterday".into(),
        _ => {
            let month = MONTHS[(date.month.clamp(1, 12) - 1) as usize];
            if date.year == now.year {
                format!("{} {month}", date.day)
            } else {
                format!("{} {month} {}", date.day, date.year)
            }
        }
    }
}

/// How the session's last run ended, and the colour for that.
fn ended(meta: &SessionMeta) -> (String, theme::Tone) {
    if let Some(why) = &meta.why_closed {
        return (format!("read-only: {why}"), theme::MUTED);
    }
    let word = state_word(meta);
    let tone = match (meta.status, meta.outcome, meta.ending) {
        (SessionStatus::Running, ..) => theme::MUTED,
        (.., Ending::CheckFailing) => theme::AMBER,
        (.., Ending::Checked) => theme::SAGE,
        (_, Some(FinishStatus::Error), _) => theme::RED,
        (_, Some(FinishStatus::Budget | FinishStatus::Incomplete), _) => theme::AMBER,
        _ => theme::MUTED,
    };
    (word.to_owned(), tone)
}

fn entries(
    all: &[&SessionMeta],
    current: Option<&str>,
    folder: &Path,
    now: Calendar,
) -> Vec<Entry> {
    all.iter()
        .map(|meta| {
            let title = listing::inline(&meta.title);
            let title = if title.is_empty() {
                "Untitled session"
            } else {
                &title
            };
            let (word, tone) = ended(meta);
            let state = if current == Some(meta.id.as_str()) {
                "open now".to_owned()
            } else {
                when(meta.updated, now)
            };
            let mut entry = Entry::new(title, &word).state(&state, theme::DIM);
            entry.note_tone = tone;
            entry.search = meta.id.clone();
            // The folder tells sessions apart only where it is another one.
            if Path::new(&meta.cwd) != folder {
                entry.search = format!("{} {}", listing::inline(&meta.cwd), meta.id);
            }
            entry.enabled = meta.why_closed.is_none() && meta.status != SessionStatus::Running;
            entry
        })
        .collect()
}

/// The id of the session to go on with. None if the list was closed, or left on
/// the session that is open already.
pub(super) fn pick(
    all: &[SessionMeta],
    current: Option<&str>,
    view: &Shared,
    color: bool,
) -> io::Result<Option<String>> {
    let mut all: Vec<&SessionMeta> = all.iter().collect();
    all.sort_by(|a, b| activity_order(b, a));
    let folder = view.lock().unwrap().cwd.clone();
    let list = List {
        title: "sessions",
        enter: "open",
        entries: entries(&all, current, &folder, local(sage_core::util::now_ms())),
        selected: 0,
        other: None,
    };
    let id = match picker::pick(list, view, color)? {
        Some(Choice::Entry(i)) => Some(all[i].id.clone()),
        _ => None,
    };
    Ok(id.filter(|id| Some(id.as_str()) != current))
}

#[cfg(test)]
mod tests {
    use super::*;
    // A fixed date and relative offsets, in the zone the list itself uses.
    const STAMP: u64 = 1_798_000_000_000;

    fn item(n: usize, day: u64, title: &str, cwd: &str) -> SessionMeta {
        let ts = STAMP - day * 86_400_000;
        SessionMeta {
            id: format!("preview-{n}"),
            title: title.into(),
            title_pending: false,
            cwd: cwd.into(),
            provider: "custom".into(),
            model: "fixture".into(),
            mode: "sage".into(),
            effort: "auto".into(),
            simulated: false,
            created: ts - 60_000,
            updated: ts,
            status: SessionStatus::Resumable,
            outcome: None,
            verified: None,
            ending: Ending::Plain,
            stats: Default::default(),
            skills: Vec::new(),
            goal: None,
            why_closed: None,
        }
    }
    #[test]
    fn continue_matches_picker_order_and_skips_unavailable_sessions() {
        let cwd = Path::new("workspace");
        let mut older = item(1, 0, "active today", "workspace");
        older.created -= 4 * 86_400_000;
        let newer = item(2, 1, "created later", "workspace");
        let mut busy = item(3, 0, "also active", "workspace");
        busy.why_closed = Some("busy".into());
        let elsewhere = item(4, 0, "other project", "elsewhere");
        let all = [newer, busy, elsewhere, older];
        assert_eq!(latest_in_folder(&all, cwd).unwrap().id, "preview-1");
    }

    #[test]
    fn a_session_says_when_it_was_last_active_and_how_it_ended() {
        let now = local(STAMP);
        assert_eq!(when(STAMP, now).len(), 5);
        assert_eq!(when(STAMP - 86_400_000, now), "yesterday");
        assert!(when(STAMP - 400 * 86_400_000, now).ends_with(" 2025"));
        let mut checked = item(1, 0, "Fix the cart", "workspace");
        checked.outcome = Some(FinishStatus::Done);
        checked.ending = Ending::Checked;
        let mut busy = item(2, 3, " ", "workspace");
        busy.why_closed = Some("busy".into());
        let mut failing = item(3, 0, "Rename", "elsewhere");
        failing.outcome = Some(FinishStatus::Yielded);
        failing.verified = Some(false);
        failing.ending = Ending::CheckFailing;
        let rows = entries(
            &[&checked, &busy, &failing],
            Some("preview-1"),
            Path::new("elsewhere"),
            now,
        );
        assert_eq!(
            (
                rows[0].name.as_str(),
                rows[0].note.as_str(),
                rows[0].state.as_str()
            ),
            ("Fix the cart", "✓ checked", "open now")
        );
        assert!(rows[0].enabled && !rows[1].enabled);
        assert_eq!(rows[1].name, "Untitled session");
        assert_eq!(rows[1].note, "read-only: busy");
        assert_eq!(rows[2].note, "check failing");
        // Another folder finds a session though the list does not show it.
        assert!(rows[0].search.contains("workspace"));
        assert!(!rows[2].search.contains("elsewhere"));
    }
}

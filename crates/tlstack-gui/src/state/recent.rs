//! Recently opened input folders.

use crate::prelude::*;

/// Most folders remembered.
pub(crate) const MAX_RECENT: usize = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RecentFolder {
    pub path: PathBuf,
    /// 0 when unknown (seeded from an old `last_input_dir`); shown as "—".
    pub frame_count: usize,
    pub last_opened_unix: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct RecentList(pub Vec<RecentFolder>);

impl RecentList {
    /// Records an open: moves `path` to the front (updating its count/time), capped at `MAX_RECENT`.
    pub(crate) fn touch(&mut self, path: PathBuf, frame_count: usize, now_unix: u64) {
        self.0.retain(|f| f.path != path);
        self.0.insert(0, RecentFolder { path, frame_count, last_opened_unix: now_unix });
        self.0.truncate(MAX_RECENT);
    }

    pub(crate) fn remove(&mut self, path: &Path) {
        self.0.retain(|f| f.path != path);
    }

    pub(crate) fn entries(&self) -> &[RecentFolder] {
        &self.0
    }
}

/// The folder was deleted or moved since it was opened.
pub(crate) fn is_missing(f: &RecentFolder) -> bool {
    !f.path.is_dir()
}

pub(crate) fn relative_time(now_unix: u64, then_unix: u64) -> String {
    let secs = now_unix.saturating_sub(then_unix);
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3_600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3_600),
        s if s < 172_800 => "yesterday".into(),
        s => format!("{} days ago", s / 86_400),
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "{n} frames · {relative}" for a recent entry; unknown parts show as "—".
pub(crate) fn recent_detail(f: &RecentFolder, now: u64) -> String {
    let count = if f.frame_count == 0 { "—".to_string() } else { format!("{} frames", f.frame_count) };
    let when = if f.last_opened_unix == 0 { "—".to_string() } else { relative_time(now, f.last_opened_unix) };
    format!("{count} · {when}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_dedupes_and_orders_newest_first() {
        let mut r = RecentList::default();
        r.touch("a".into(), 10, 1);
        r.touch("b".into(), 20, 2);
        r.touch("a".into(), 11, 3);
        let p: Vec<_> = r.entries().iter().map(|f| f.path.clone()).collect();
        assert_eq!(p, vec![PathBuf::from("a"), PathBuf::from("b")]);
        assert_eq!(r.entries()[0].frame_count, 11);
    }

    #[test]
    fn caps_at_eight() {
        let mut r = RecentList::default();
        for i in 0..12 {
            r.touch(format!("d{i}").into(), 1, i);
        }
        assert_eq!(r.entries().len(), MAX_RECENT);
        assert_eq!(r.entries()[0].path, PathBuf::from("d11"));
    }

    #[test]
    fn recent_missing_folder_is_flagged() {
        let f = RecentFolder { path: "Z:/definitely/not/here".into(), frame_count: 3, last_opened_unix: 0 };
        assert!(is_missing(&f));
    }

    #[test]
    fn relative_time_buckets() {
        assert_eq!(relative_time(100, 90), "just now");
        assert_eq!(relative_time(3_600 * 5, 0), "5 h ago");
        assert_eq!(relative_time(86_400 + 10, 0), "yesterday");
        assert_eq!(relative_time(86_400 * 3, 0), "3 days ago");
    }
}

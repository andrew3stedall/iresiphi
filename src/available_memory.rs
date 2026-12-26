//! Read the memory available to this process when limits are first needed.

/// Sample once so default policies within one process agree and parsing stays cheap.
pub(crate) fn at_start() -> Option<usize> {
    static MEMORY: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *MEMORY.get_or_init(detect)
}

#[cfg(target_os = "linux")]
fn detect() -> Option<usize> {
    use std::{fs, path::Path};
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let available = info.lines().find_map(|line| {
        let kb: usize = line
            .strip_prefix("MemAvailable:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        kb.checked_mul(1024)
    })?;
    let Some(group) = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|groups| {
            groups
                .lines()
                .find_map(|line| line.strip_prefix("0::/"))
                .map(str::to_owned)
        })
    else {
        return Some(available);
    };
    let root = Path::new("/sys/fs/cgroup");
    // A parent cgroup can cap a process even when its own group has no limit.
    let budget = root.join(group);
    let get = |path: &Path, file| {
        fs::read_to_string(path.join(file))
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let reclaimable = |path: &Path| {
        let Ok(stat) = fs::read_to_string(path.join("memory.stat")) else {
            return 0;
        };
        stat.lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(' ')?;
                matches!(key, "inactive_file" | "slab_reclaimable")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .fold(0usize, usize::saturating_add)
    };
    Some(
        budget
            .ancestors()
            .take_while(|path| path.starts_with(root))
            .fold(available, |available, path| {
                match get(path, "memory.max").zip(get(path, "memory.current")) {
                    Some((limit, current)) => {
                        let used = current.saturating_sub(reclaimable(path));
                        available.min(limit.saturating_sub(used))
                    }
                    None => available,
                }
            }),
    )
}

#[cfg(windows)]
fn detect() -> Option<usize> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // The structure has the size expected by GlobalMemoryStatusEx.
    let ok = unsafe { GlobalMemoryStatusEx(&mut memory) };
    (ok != 0).then(|| memory.ullAvailPhys.min(usize::MAX as u64) as usize)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn detect() -> Option<usize> {
    None
}

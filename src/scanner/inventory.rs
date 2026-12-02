//! Persistent source snapshots and bounded point discovery.
use super::*;
use crate::history::now_timestamp;
use std::cell::OnceCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub const CACHE_SCHEMA_VERSION: u32 = 1;
const SOURCES: [Source; 5] = [
    Source::Apt,
    Source::Snap,
    Source::Flatpak,
    Source::AppImage,
    Source::Manual,
];
const DPKG_STATUS: &str = "/var/lib/dpkg/status";
const DPKG_INFO: &str = "/var/lib/dpkg/info";
const MAX_POINT_ENTRIES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanMode {
    CacheHit,
    Incremental,
    Full,
    TargetedSource(Source),
    TargetedDirectory(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanReport {
    pub apps: Vec<AppEntry>,
    pub mode: ScanMode,
    pub refreshed_sources: Vec<Source>,
    pub reused_sources: Vec<Source>,
    pub elapsed_ms: u64,
    pub cached_at: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SourceFingerprint {
    base: u64,
    dependencies: u64,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    generation: u64,
    fingerprint: SourceFingerprint,
    dependencies: Vec<PathBuf>,
    apps: Vec<AppEntry>,
}

#[derive(Serialize, Deserialize)]
struct Inventory {
    schema_version: u32,
    cached_at: String,
    sources: HashMap<Source, Snapshot>,
    point_apps: Vec<AppEntry>,
}

impl Default for Inventory {
    fn default() -> Self {
        Self {
            schema_version: CACHE_SCHEMA_VERSION,
            cached_at: String::new(),
            sources: HashMap::new(),
            point_apps: Vec::new(),
        }
    }
}

pub fn cache_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().filter(|p| p.is_absolute()).map(|p| p.join(".cache")))
        .map(|p| p.join("pakscope/inventory_cache.json"))
}

fn lock_cache(path: &Path) -> std::io::Result<File> {
    fs::create_dir_all(path.parent().expect("cache directory"))?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

pub fn clear_scan_cache() -> Result<(), String> {
    let Some(path) = cache_path() else {
        return Ok(());
    };
    if !path.parent().is_some_and(Path::exists) {
        return Ok(());
    }
    let _lock = lock_cache(&path).map_err(|e| format!("无法锁定扫描缓存：{e}"))?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("清除扫描缓存失败：{e}")),
    }
}

fn load(path: &Path) -> Inventory {
    File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Inventory>(BufReader::new(file)).ok())
        .filter(|cache| cache.schema_version == CACHE_SCHEMA_VERSION)
        .unwrap_or_default()
}

fn save(path: &Path, inventory: &Inventory) -> std::io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (temp, file) = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        let mut output = BufWriter::new(file);
        serde_json::to_writer(&mut output, inventory)?;
        output.flush()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn stat(path: &Path) -> Option<(i64, i64, u64)> {
    path.metadata()
        .ok()
        .map(|meta| (meta.mtime(), meta.mtime_nsec(), meta.len()))
}

fn hash_path(hash: &mut DefaultHasher, path: &Path) {
    path.hash(hash);
    stat(path).hash(hash);
}

fn dependencies_fingerprint(paths: &[PathBuf]) -> u64 {
    let mut hash = DefaultHasher::new();
    for path in paths {
        hash_path(&mut hash, path);
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.mtime(), meta.mtime_nsec(), meta.len()))
            .hash(&mut hash);
    }
    hash.finish()
}

fn hash_children(
    hash: &mut DefaultHasher,
    dir: &Path,
    filter: impl Fn(&fs::DirEntry) -> bool,
    metadata: bool,
) {
    hash_path(hash, dir);
    let Ok(entries) = fs::read_dir(dir) else {
        false.hash(hash);
        return;
    };
    true.hash(hash);
    let mut entries: Vec<_> = entries
        .flatten()
        .filter(filter)
        .map(|entry| entry.file_name())
        .collect();
    entries.sort_unstable();
    entries.len().hash(hash);
    for name in entries {
        name.hash(hash);
        if metadata {
            stat(&dir.join(name)).hash(hash);
        }
    }
}

fn hash_desktops(hash: &mut DefaultHasher, dir: &Path) {
    hash_children(
        hash,
        dir,
        |e| e.path().extension().is_some_and(|ext| ext == "desktop"),
        true,
    );
}

fn hash_appimages(hash: &mut DefaultHasher, dir: &Path) {
    hash_path(hash, dir);
    let paths = appimage_probe_paths(dir);
    paths.len().hash(hash);
    for path in paths {
        hash_path(hash, &path);
    }
}

#[derive(Default)]
struct SharedFingerprints {
    desktops: OnceCell<u64>,
    dpkg: OnceCell<u64>,
}

fn source_base_fingerprint(source: Source, opts: &ScanOptions, shared: &SharedFingerprints) -> u64 {
    let mut hash = DefaultHasher::new();
    home().hash(&mut hash);
    if source != Source::AppImage {
        opts.include_cli.hash(&mut hash);
    }
    match source {
        Source::Apt | Source::Manual | Source::AppImage => {
            shared
                .desktops
                .get_or_init(|| {
                    let mut hash = DefaultHasher::new();
                    for (dir, _) in desktop_dirs() {
                        hash_desktops(&mut hash, &dir);
                    }
                    hash.finish()
                })
                .hash(&mut hash);
            if source != Source::AppImage {
                // A launcher can move between APT and Manual when its ownership changes.
                shared
                    .dpkg
                    .get_or_init(|| {
                        let mut hash = DefaultHasher::new();
                        hash_path(&mut hash, Path::new(DPKG_STATUS));
                        hash_children(&mut hash, Path::new(DPKG_INFO), |_| true, false);
                        hash.finish()
                    })
                    .hash(&mut hash);
            }
            if source == Source::Manual && opts.include_cli {
                hash_children(
                    &mut hash,
                    Path::new("/opt"),
                    |e| e.file_type().is_ok_and(|kind| kind.is_dir()),
                    true,
                );
                for (dir, _) in local_bin_dirs() {
                    hash_children(&mut hash, &dir, |_| true, true);
                }
            }
            if source == Source::AppImage {
                opts.scan_downloads_appimage.hash(&mut hash);
                for root in appimage_roots(opts) {
                    hash_appimages(&mut hash, &root);
                }
            }
        }
        Source::Snap => {
            hash_children(&mut hash, Path::new("/snap"), |_| true, true);
            hash_path(&mut hash, Path::new("/var/lib/snapd/state.json"));
            hash_desktops(&mut hash, Path::new("/var/lib/snapd/desktop/applications"));
        }
        Source::Flatpak => {
            for root in std::iter::once(PathBuf::from("/var/lib/flatpak"))
                .chain(home().map(|h| h.join(".local/share/flatpak")))
            {
                for kind in ["app", "runtime"] {
                    hash_children(&mut hash, &root.join(kind), |_| true, true);
                }
                // Flatpak deployment transactions retarget the repository ref.
                hash_path(&mut hash, &root.join("repo"));
                hash_desktops(&mut hash, &root.join("exports/share/applications"));
            }
        }
    }
    hash.finish()
}

fn refresh_sources(
    sources: &[Source],
    opts: &ScanOptions,
) -> HashMap<Source, (Vec<AppEntry>, Vec<PathBuf>)> {
    let mut result = HashMap::new();
    let apt = sources.contains(&Source::Apt);
    let manual = sources.contains(&Source::Manual);
    if apt || manual {
        let mut targets = Vec::new();
        let apps = scan_desktop_and_apt(opts, apt, manual, &mut targets);
        let (apt_apps, manual_apps): (Vec<_>, Vec<_>) =
            apps.into_iter().partition(|app| app.source == Source::Apt);
        if apt {
            result.insert(Source::Apt, (apt_apps, Vec::new()));
        }
        if manual {
            result.insert(Source::Manual, (manual_apps, targets));
        }
    }
    for source in sources {
        let mut targets = Vec::new();
        let apps = match source {
            Source::Apt | Source::Manual => continue,
            Source::Snap => snap_apps(opts),
            Source::Flatpak => {
                let mut apps = flatpak_apps(false, &mut targets);
                if opts.include_cli {
                    apps.extend(flatpak_apps(true, &mut targets));
                }
                apps
            }
            Source::AppImage => appimages(opts, &mut targets),
        };
        result.insert(*source, (apps, targets));
    }
    result
}

fn finish_apps(mut apps: Vec<AppEntry>) -> Vec<AppEntry> {
    apps.sort_by_cached_key(|a| {
        (
            a.name.to_lowercase(),
            a.source.as_key(),
            a.id.clone(),
            a.path.clone(),
            a.launcher.clone(),
        )
    });
    let mut seen = HashSet::new();
    apps.retain(|app| {
        if app.source == Source::AppImage {
            seen.insert((app.source, String::new(), app.path.clone(), String::new()))
        } else {
            seen.insert((
                app.source,
                app.id.clone(),
                app.path.clone(),
                app.launcher.clone(),
            ))
        }
    });
    annotate_multi_source_duplicates(&mut apps);
    apps
}

impl Inventory {
    fn report(&self, mode: ScanMode, refreshed_sources: Vec<Source>, start: Instant) -> ScanReport {
        let reused_sources = SOURCES
            .into_iter()
            .filter(|source| {
                self.sources.contains_key(source) && !refreshed_sources.contains(source)
            })
            .collect();
        let regular: Vec<_> = self
            .sources
            .values()
            .flat_map(|snapshot| &snapshot.apps)
            .collect();
        let mut launcher_sources = HashMap::new();
        for app in &regular {
            if !app.launcher.is_empty()
                && matches!(app.source, Source::Apt | Source::AppImage | Source::Manual)
            {
                let priority = (
                    self.sources[&app.source].generation,
                    match app.source {
                        Source::AppImage => 2,
                        Source::Apt => 1,
                        _ => 0,
                    },
                );
                let choice = launcher_sources
                    .entry(app.launcher.as_str())
                    .or_insert((priority, app.source));
                if priority > choice.0 {
                    *choice = (priority, app.source);
                }
            }
        }
        let regular: Vec<_> = regular
            .into_iter()
            .filter(|app| {
                !matches!(app.source, Source::Apt | Source::AppImage | Source::Manual)
                    || launcher_sources
                        .get(app.launcher.as_str())
                        .is_none_or(|&(_, source)| source == app.source)
            })
            .collect();
        let paths: HashSet<_> = regular.iter().map(|app| app.path.as_str()).collect();
        let launchers: HashSet<_> = regular.iter().map(|app| app.launcher.as_str()).collect();
        let images: HashSet<_> = regular
            .iter()
            .filter(|app| app.source == Source::AppImage)
            .map(|app| app.path.as_str())
            .collect();
        let apps = regular
            .iter()
            .copied()
            .chain(self.point_apps.iter().filter(|point| {
                // A regular source refresh can rediscover a point entry with better metadata.
                if point.launcher.is_empty() {
                    !paths.contains(point.path.as_str())
                } else {
                    !launchers.contains(point.launcher.as_str())
                        && !(point.source == Source::AppImage
                            && images.contains(point.path.as_str()))
                }
            }))
            .cloned()
            .collect();
        ScanReport {
            apps: finish_apps(apps),
            mode,
            refreshed_sources,
            reused_sources,
            elapsed_ms: start.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
            cached_at: self.cached_at.clone(),
        }
    }
}

fn same_point(app: &AppEntry, point: &AppEntry) -> bool {
    if !point.launcher.is_empty() {
        app.launcher == point.launcher
            || (point.source == Source::AppImage
                && app.source == Source::AppImage
                && app.path == point.path)
    } else {
        !point.path.is_empty() && app.path == point.path
    }
}

fn update_inventory(
    cache: &mut Inventory,
    mode: ScanMode,
    base_fingerprint: impl Fn(Source) -> u64,
    refresh: impl FnOnce(&[Source]) -> HashMap<Source, (Vec<AppEntry>, Vec<PathBuf>)>,
) -> Vec<Source> {
    let mut changed = Vec::new();
    let mut fingerprints = HashMap::new();
    for source in SOURCES {
        let previous = cache.sources.get(&source);
        if let ScanMode::TargetedSource(target) = &mode {
            if *target != source && previous.is_some() {
                continue;
            }
        }
        let base = base_fingerprint(source);
        let force = matches!(mode, ScanMode::Full | ScanMode::TargetedSource(_));
        let unchanged = previous.is_some_and(|old| {
            old.fingerprint.base == base
                && old.fingerprint.dependencies == dependencies_fingerprint(&old.dependencies)
        });
        if force || !unchanged {
            changed.push(source);
            fingerprints.insert(source, base);
        }
    }
    if !changed.is_empty() {
        let generation = cache
            .sources
            .values()
            .map(|snapshot| snapshot.generation)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        for (source, (apps, mut dependencies)) in refresh(&changed) {
            dependencies.sort_unstable();
            dependencies.dedup();
            let fingerprint = SourceFingerprint {
                base: fingerprints[&source],
                dependencies: dependencies_fingerprint(&dependencies),
            };
            cache.sources.insert(
                source,
                Snapshot {
                    generation,
                    fingerprint,
                    dependencies,
                    apps,
                },
            );
        }
        cache.cached_at = now_timestamp();
    }
    changed
}

fn scan_cached(opts: &ScanOptions, mut mode: ScanMode) -> ScanReport {
    let start = Instant::now();
    let path = cache_path();
    let lock = path.as_deref().and_then(|p| lock_cache(p).ok());
    let mut inventory = if mode == ScanMode::Full {
        Inventory::default()
    } else {
        path.as_deref().map(load).unwrap_or_default()
    };
    if mode == ScanMode::Incremental
        && inventory.sources.is_empty()
        && inventory.point_apps.is_empty()
    {
        mode = ScanMode::Full;
    }
    let shared = SharedFingerprints::default();
    let refreshed = update_inventory(
        &mut inventory,
        mode.clone(),
        |source| source_base_fingerprint(source, opts, &shared),
        |sources| refresh_sources(sources, opts),
    );
    if refreshed.is_empty() {
        mode = ScanMode::CacheHit;
    } else {
        inventory.point_apps.retain(|app| {
            let exists = if app.launcher.is_empty() || app.source == Source::AppImage {
                Path::new(&app.path).exists()
            } else {
                Path::new(&app.launcher).exists()
            };
            exists && mode != ScanMode::TargetedSource(app.source)
        });
        if let (Some(path), Some(_)) = (&path, &lock) {
            let _ = save(path, &inventory);
        }
    }
    inventory.report(mode, refreshed, start)
}

pub fn scan_incremental(opts: &ScanOptions) -> ScanReport {
    if !opts.use_cache {
        return scan_full_and_cache(opts);
    }
    scan_cached(opts, ScanMode::Incremental)
}

pub fn scan_full_and_cache(opts: &ScanOptions) -> ScanReport {
    scan_cached(opts, ScanMode::Full)
}

pub fn scan_source_targeted(source: Source, opts: &ScanOptions) -> ScanReport {
    scan_cached(opts, ScanMode::TargetedSource(source))
}

fn point_files(dir: &Path, depth: usize, budget: &mut usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || *budget == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            point_files(&entry.path(), depth - 1, budget, out);
        } else {
            out.push(entry.path());
        }
    }
}

fn point_entries(dir: &Path) -> Vec<AppEntry> {
    let mut files = Vec::new();
    let mut budget = MAX_POINT_ENTRIES;
    point_files(dir, 2, &mut budget, &mut files);
    files.sort_unstable();
    let scope = if home()
        .and_then(|h| h.canonicalize().ok())
        .is_some_and(|h| dir.starts_with(h))
    {
        InstallScope::User
    } else {
        InstallScope::System
    };
    let mut launchers = HashMap::new();
    let mut desktop_targets = HashSet::new();
    let mut apps = Vec::new();
    for file in &files {
        if file.extension().is_none_or(|e| e != "desktop")
            || !file.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let mut content = String::new();
        if File::open(file)
            .and_then(|file| file.take(256 * 1024).read_to_string(&mut content))
            .is_err()
        {
            continue;
        }
        let Some(meta) = desktop_parse(&content) else {
            continue;
        };
        if let Some(target) = detect_appimage_target(&meta).and_then(|p| p.canonicalize().ok()) {
            if files.binary_search(&target).is_ok() && target.is_file() {
                launchers.insert(
                    target,
                    PairedLauncher {
                        launcher_path: file.display().to_string(),
                        meta,
                    },
                );
                continue;
            }
        }
        let (path, missing) = executable_from_desktop(&meta.exec, &meta.try_exec);
        if let Ok(real) = Path::new(&path).canonicalize() {
            desktop_targets.insert(real);
        }
        let id = file.file_stem().unwrap_or_default().to_string_lossy();
        let mut app = AppEntry::minimal(Source::Manual, &id, &path);
        app.scope = scope;
        app.confidence = "局部定点扫描：桌面快捷方式".into();
        app.version = "—".into();
        app.name = meta.name;
        app.generic_name = meta.generic_name;
        app.summary = meta.comment;
        app.launcher = file.display().to_string();
        app.command = meta.exec;
        app.icon = meta.icon;
        app.categories = meta.categories;
        app.broken_launcher = missing;
        app.user_data = discover_user_data(Source::Manual, &app.id);
        apps.push(app);
    }
    for file in files {
        if is_appimage_path(&file) && file.symlink_metadata().is_ok_and(|m| m.is_file()) {
            apps.push(build_appimage_entry(&file, launchers.remove(&file)));
        } else if file.extension().is_none_or(|e| e != "desktop")
            && !file
                .canonicalize()
                .is_ok_and(|p| desktop_targets.contains(&p))
            && standalone_executable(&file, None)
        {
            apps.push(local_entry(
                &file,
                scope,
                true,
                "局部定点扫描：本地可执行文件",
            ));
        }
    }
    apps
}

fn inside_dir(raw: &str, dir: &Path) -> bool {
    let path = Path::new(raw);
    path.starts_with(dir) || path.canonicalize().is_ok_and(|p| p.starts_with(dir))
}

pub fn scan_directory_targeted(dir: &Path, _opts: &ScanOptions) -> Result<ScanReport, String> {
    scan_directory_with_cache(dir, cache_path().as_deref())
}

fn scan_directory_with_cache(dir: &Path, path: Option<&Path>) -> Result<ScanReport, String> {
    let start = Instant::now();
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("目录无法访问：{e}"))?;
    if !dir.is_dir() {
        return Err("定点扫描目标必须是文件夹".into());
    }
    if dir == Path::new("/")
        || ["/proc", "/sys", "/dev", "/etc", "/boot", "/run"]
            .iter()
            .any(|p| dir.starts_with(p))
    {
        return Err("禁止定点扫描根目录或系统核心目录".into());
    }
    fs::read_dir(&dir).map_err(|e| format!("无法读取扫描目录：{e}"))?;
    let lock = path
        .map(lock_cache)
        .transpose()
        .map_err(|e| format!("无法锁定扫描缓存：{e}"))?;
    let mut inventory = path.map(load).unwrap_or_default();
    let mut point_apps = point_entries(&dir);
    let affected = |app: &AppEntry| inside_dir(&app.path, &dir) || inside_dir(&app.launcher, &dir);
    let mut refreshed = HashSet::from([Source::AppImage, Source::Manual]);
    let mut replace = |app: &AppEntry| {
        if !affected(app) {
            return true;
        }
        refreshed.insert(app.source);
        let managed = matches!(app.source, Source::Apt | Source::Snap | Source::Flatpak);
        let match_point = |point: &AppEntry| {
            same_point(app, point)
                || (app.source == Source::AppImage
                    && point.source == Source::AppImage
                    && app.path == point.path)
        };
        if let Some(point) = point_apps.iter_mut().find(|point| match_point(point)) {
            if managed {
                let mut replacement = app.clone();
                if !point.launcher.is_empty() && point.launcher == app.launcher {
                    replacement.name.clone_from(&point.name);
                    replacement.path.clone_from(&point.path);
                    replacement.command.clone_from(&point.command);
                    replacement.broken_launcher = point.broken_launcher;
                }
                *point = replacement;
            } else if app.source == Source::AppImage
                && point.launcher.is_empty()
                && !app.launcher.is_empty()
                && !inside_dir(&app.launcher, &dir)
            {
                point.launcher.clone_from(&app.launcher);
                point.name.clone_from(&app.name);
                point.generic_name.clone_from(&app.generic_name);
                point.summary.clone_from(&app.summary);
                point.icon.clone_from(&app.icon);
                point.categories.clone_from(&app.categories);
            }
        } else if managed {
            // Package metadata survives point scans of installed paths that still exist.
            return [app.path.as_str(), app.launcher.as_str()]
                .iter()
                .any(|path| inside_dir(path, &dir) && Path::new(path).exists());
        }
        false
    };
    for snapshot in inventory.sources.values_mut() {
        snapshot.apps.retain(&mut replace);
    }
    inventory.point_apps.retain(replace);
    inventory.point_apps.extend(point_apps);
    inventory.cached_at = now_timestamp();
    if let (Some(path), Some(_)) = (path, &lock) {
        save(path, &inventory).map_err(|e| format!("保存扫描缓存失败：{e}"))?;
    }
    Ok(inventory.report(
        ScanMode::TargetedDirectory(dir.display().to_string()),
        SOURCES
            .into_iter()
            .filter(|source| refreshed.contains(source))
            .collect(),
        start,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::tests::Fixture;

    fn fake_refresh(sources: &[Source]) -> HashMap<Source, (Vec<AppEntry>, Vec<PathBuf>)> {
        sources
            .iter()
            .map(|&source| {
                (
                    source,
                    (
                        vec![AppEntry::minimal(source, source.as_key(), "")],
                        Vec::new(),
                    ),
                )
            })
            .collect()
    }

    #[test]
    fn persisted_cache_hit_skips_all_scanners_and_refresh_is_selective() {
        let fixture = Fixture::new();
        let path = fixture.path().join("cache.json");
        let mut cache = Inventory::default();
        assert_eq!(
            update_inventory(&mut cache, ScanMode::Full, |_| 1, fake_refresh),
            SOURCES
        );
        save(&path, &cache).unwrap();
        let mut cache = load(&path);
        let timestamp = cache.cached_at.clone();
        let refreshed = update_inventory(
            &mut cache,
            ScanMode::Incremental,
            |_| 1,
            |_| {
                panic!("cache hit ran a scanner");
            },
        );
        let report = cache.report(ScanMode::CacheHit, refreshed, Instant::now());
        assert_eq!(report.mode, ScanMode::CacheHit);
        assert_eq!(report.reused_sources, SOURCES);
        assert_eq!(report.apps.len(), SOURCES.len());
        assert_eq!(report.cached_at, timestamp);

        let refreshed = update_inventory(
            &mut cache,
            ScanMode::Incremental,
            |source| if source == Source::Snap { 2 } else { 1 },
            |sources| {
                assert_eq!(sources, [Source::Snap]);
                let mut scans = fake_refresh(sources);
                scans.get_mut(&Source::Snap).unwrap().0[0].version = "2".into();
                scans
            },
        );
        let report = cache.report(ScanMode::Incremental, refreshed, Instant::now());
        assert_eq!(report.refreshed_sources, [Source::Snap]);
        assert_eq!(report.reused_sources.len(), SOURCES.len() - 1);
        assert_eq!(
            report
                .apps
                .iter()
                .find(|app| app.source == Source::Snap)
                .unwrap()
                .version,
            "2"
        );
    }

    #[test]
    fn targeted_source_refreshes_only_selected_snapshot_after_bootstrap() {
        let fixture = Fixture::new();
        let path = fixture.path().join("cache.json");
        let mut cache = Inventory::default();
        let mode = ScanMode::TargetedSource(Source::Manual);
        assert_eq!(
            update_inventory(&mut cache, mode.clone(), |_| 1, fake_refresh),
            SOURCES
        );
        save(&path, &cache).unwrap();
        let mut cache = load(&path);
        let refreshed = update_inventory(
            &mut cache,
            mode.clone(),
            |source| {
                assert_eq!(source, Source::Manual);
                2
            },
            |sources| {
                assert_eq!(sources, [Source::Manual]);
                HashMap::from([(Source::Manual, (Vec::new(), Vec::new()))])
            },
        );
        let report = cache.report(mode.clone(), refreshed, Instant::now());
        assert_eq!(report.mode, mode);
        assert_eq!(report.refreshed_sources, [Source::Manual]);
        assert_eq!(report.apps.len(), SOURCES.len() - 1);

        cache.schema_version += 1;
        save(&path, &cache).unwrap();
        assert!(load(&path).sources.is_empty());
    }

    #[test]
    fn fingerprint_observes_appimage_changes_and_launcher_targets() {
        let fixture = Fixture::new();
        let root = fixture.path().join("images");
        let dir = root.join("nested");
        fs::create_dir_all(&dir).unwrap();
        let opts = ScanOptions {
            custom_appimage_dirs: vec![root.display().to_string()],
            ..ScanOptions::default()
        };
        let base = |source| source_base_fingerprint(source, &opts, &SharedFingerprints::default());
        let unchanged = base(Source::Snap);
        let original = base(Source::AppImage);
        let image = dir.join("Tool.AppImage");
        fs::write(&image, b"original").unwrap();
        let installed = base(Source::AppImage);
        assert_ne!(original, installed);
        fs::write(&image, b"replacement with different size").unwrap();
        assert_ne!(installed, base(Source::AppImage));
        assert_eq!(unchanged, base(Source::Snap));

        let external = fixture.path().join("external.AppImage");
        let mut cache = Inventory::default();
        update_inventory(&mut cache, ScanMode::Full, base, |sources| {
            let mut records = fake_refresh(sources);
            for source in [Source::AppImage, Source::Manual] {
                records.get_mut(&source).unwrap().1.push(external.clone());
            }
            records
        });
        fs::write(&external, b"now present").unwrap();
        assert_eq!(
            update_inventory(&mut cache, ScanMode::Incremental, base, fake_refresh),
            [Source::AppImage, Source::Manual]
        );
    }

    #[test]
    fn point_scan_pairs_launchers_replaces_deleted_entries_and_stays_bounded() {
        let fixture = Fixture::new();
        let scan_dir = fixture.path().join("point");
        let child = scan_dir.join("level1");
        let deep = child.join("level2");
        fs::create_dir_all(&deep).unwrap();
        let image = child.join("Tool.AppImage");
        let launcher = scan_dir.join("tool.desktop");
        let executable = scan_dir.join("test-command");
        fs::write(&image, b"AppImage").unwrap();
        fs::write(
            &launcher,
            format!(
                "[Desktop Entry]\nType=Application\nName=Tool\nExec={}\n",
                image.display()
            ),
        )
        .unwrap();
        for path in [
            &executable,
            &deep.join("too-deep"),
            &fixture.path().join("outside"),
        ] {
            fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(fixture.path(), scan_dir.join("external")).unwrap();
        let cache_path = fixture.path().join("cache.json");
        let mut cache = Inventory::default();
        update_inventory(&mut cache, ScanMode::Full, |_| 1, fake_refresh);
        cache
            .sources
            .get_mut(&Source::Manual)
            .unwrap()
            .apps
            .push(AppEntry::minimal(
                Source::Manual,
                "stale",
                &scan_dir.join("vanished").display().to_string(),
            ));
        save(&cache_path, &cache).unwrap();

        let scan = || scan_directory_with_cache(&scan_dir, Some(&cache_path)).unwrap();
        let report = scan();
        assert_eq!(
            report.mode,
            ScanMode::TargetedDirectory(scan_dir.display().to_string())
        );
        assert_eq!(report.refreshed_sources, [Source::AppImage, Source::Manual]);
        assert_eq!(
            report.reused_sources,
            [Source::Apt, Source::Snap, Source::Flatpak]
        );
        let paired = report.apps.iter().find(|app| app.id == "Tool").unwrap();
        assert_eq!(paired.source, Source::AppImage);
        assert_eq!(paired.launcher, launcher.display().to_string());
        assert!(report
            .apps
            .iter()
            .any(|app| app.id == "test-command" && app.is_cli));
        assert!(!report
            .apps
            .iter()
            .any(|app| ["stale", "tool", "outside", "too-deep"].contains(&app.id.as_str())));
        fs::remove_file(&executable).unwrap();
        assert!(!scan().apps.iter().any(|app| app.id == "test-command"));
        assert_eq!(scan().apps.len(), report.apps.len() - 1);
        for blocked in [
            Path::new("/"),
            Path::new("/etc"),
            Path::new("/proc/self"),
            &image,
            &executable,
        ] {
            assert!(scan_directory_with_cache(blocked, Some(&cache_path)).is_err());
        }
    }
}

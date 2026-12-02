use pakscope::scanner::{
    clear_scan_cache, export_apps_csv, export_apps_json, export_apps_tsv, scan_directory_targeted,
    scan_full_and_cache, scan_incremental, scan_source_targeted, ScanOptions, Source,
};
use pakscope::settings::Settings;
use pakscope::updater::{check_for_updates, UpdateCheckResult, CURRENT_VERSION};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("pakscope-scan {CURRENT_VERSION}");
        return;
    }
    if args.iter().any(|a| a == "--check-update") {
        match check_for_updates() {
            Ok(UpdateCheckResult::UpdateAvailable(rel)) => {
                println!(
                    "发现新版本: {} (当前 v{}) -> {}",
                    rel.tag_name, CURRENT_VERSION, rel.html_url
                );
            }
            Ok(UpdateCheckResult::UpToDate {
                current_version,
                latest,
            }) => {
                println!(
                    "当前已是最新版本: v{} (GitHub 最新 {})",
                    current_version, latest.tag_name
                );
            }
            Ok(UpdateCheckResult::NoReleasesYet {
                current_version,
                releases_url,
            }) => {
                println!(
                    "当前运行 v{}，仓库尚未发布正式 Release: {}",
                    current_version, releases_url
                );
            }
            Err(err) => {
                eprintln!("检查更新失败: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Err(error) = scan(&args[1..]) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

enum Selection {
    Incremental,
    Full,
    Source(Source),
    Directory(PathBuf),
}

fn scan(args: &[String]) -> Result<(), String> {
    let mut opts = ScanOptions::from_settings(&Settings::load());
    let mut selection = Selection::Incremental;
    let mut clear = false;
    let mut stats = false;
    let mut json = false;
    let mut csv = false;
    let mut tsv = false;
    let mut all = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next_selection = match arg.as_str() {
            "--all" | "--include-cli" => {
                opts.include_cli = true;
                all = true;
                continue;
            }
            "--clear-cache" => {
                clear = true;
                continue;
            }
            "--stats" => {
                stats = true;
                continue;
            }
            "--json" => {
                json = true;
                continue;
            }
            "--csv" => {
                csv = true;
                continue;
            }
            "--tsv" => {
                tsv = true;
                continue;
            }
            "--full" => Selection::Full,
            "--source" => {
                let source = match args.next().map(String::as_str) {
                    Some("apt") => Source::Apt,
                    Some("snap") => Source::Snap,
                    Some("flatpak") => Source::Flatpak,
                    Some("appimage") => Source::AppImage,
                    Some("manual") => Source::Manual,
                    _ => return Err("--source 需要 apt、snap、flatpak、appimage 或 manual".into()),
                };
                Selection::Source(source)
            }
            "--dir" => Selection::Directory(PathBuf::from(
                args.next()
                    .filter(|arg| !arg.starts_with("--"))
                    .ok_or("--dir 需要目录路径")?,
            )),
            "--help" | "-h" => {
                println!("pakscope-scan [--all | --include-cli] [--full | --source <apt|snap|flatpak|appimage|manual> | --dir <path>] [--clear-cache] [--stats] [--json | --csv | --tsv] [--check-update | --version]");
                return Ok(());
            }
            _ => return Err(format!("未知选项 {arg}")),
        };
        if !matches!(selection, Selection::Incremental) {
            return Err("--full、--source 和 --dir 请择一使用".into());
        }
        selection = next_selection;
    }
    if clear {
        clear_scan_cache()?;
        if matches!(selection, Selection::Incremental) && !(stats || json || csv || tsv || all) {
            return Ok(());
        }
    }
    let report = match selection {
        Selection::Incremental => scan_incremental(&opts),
        Selection::Full => scan_full_and_cache(&opts),
        Selection::Source(source) => scan_source_targeted(source, &opts),
        Selection::Directory(dir) => scan_directory_targeted(&dir, &opts)?,
    };
    if stats {
        let sources = |items: &[Source]| {
            items
                .iter()
                .map(Source::as_key)
                .collect::<Vec<_>>()
                .join(",")
        };
        eprintln!(
            "mode={:?} refreshed=[{}] reused=[{}] count={} elapsed_ms={}",
            report.mode,
            sources(&report.refreshed_sources),
            sources(&report.reused_sources),
            report.apps.len(),
            report.elapsed_ms
        );
    }
    if json {
        println!("{}", export_apps_json(&report.apps)?);
    } else if csv {
        print!("{}", export_apps_csv(&report.apps));
    } else {
        print!("{}", export_apps_tsv(&report.apps));
    }
    Ok(())
}

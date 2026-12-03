//! `dmctl` — headless CLI and stdio MCP server for DrukhalManager.

mod backup;
mod crash;
mod mcp;
mod ops;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn print_usage() {
    eprintln!(
        "dmctl {} — headless DrukhalManager control\n\n\
         USAGE:\n  \
           dmctl status [--collection NAME] [--json]\n  \
           dmctl scan [--json]\n  \
           dmctl freshness [--collection NAME] [--json]\n  \
           dmctl rebuild [--collection NAME] [--backup-dir DIR] [--dry-run] [--json]\n  \
           dmctl validate [--patch DIR] [--no-freshness] [--json]\n  \
           dmctl stash <set> <files...> [--collection NAME] [--json]\n  \
           dmctl restore <set> [--collection NAME] [--json]\n  \
           dmctl crash <crash-dir>\n  \
           dmctl mcp\n",
        env!("CARGO_PKG_VERSION")
    );
}

fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        return 2;
    };
    let rest = &args[1..];

    match cmd {
        "-h" | "--help" | "help" => {
            print_usage();
            0
        }
        "mcp" | "serve" => mcp::run_stdio(),
        "status" => cmd_status(rest),
        "scan" => cmd_scan(rest),
        "freshness" => cmd_freshness(rest),
        "rebuild" => cmd_rebuild(rest),
        "validate" => cmd_validate(rest),
        "stash" => cmd_stash(rest),
        "restore" => cmd_restore(rest),
        "crash" => cmd_crash(rest),
        other => {
            eprintln!("unknown subcommand: {other}");
            print_usage();
            2
        }
    }
}

fn print_json<T: serde::Serialize>(val: &T) -> i32 {
    match serde_json::to_string_pretty(val) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("failed to format JSON: {e}");
            1
        }
    }
}

fn cmd_status(args: &[String]) -> i32 {
    let mut collection: Option<String> = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--collection" => {
                let Some(c) = it.next() else {
                    eprintln!("--collection requires a value");
                    return 2;
                };
                collection = Some(c.clone());
            }
            other => {
                eprintln!("unknown status argument: {other}");
                return 2;
            }
        }
    }

    match ops::status(collection.as_deref()) {
        Ok(res) if json => print_json(&res),
        Ok(res) => {
            println!("Collection: {} (active: {})", res.inspected_collection, res.active_collection);
            println!(
                "Patch:      {} ({})",
                res.patch_root.display(),
                if res.patch_exists { "present" } else { "missing" }
            );
            println!("Pinned:     {} (enabled: {})", res.pinned_last, res.patch_enabled);
            println!(
                "Mods:       {} enabled ({} non-patch), {} disabled, {} total",
                res.enabled_mods, res.enabled_non_patch_mods, res.disabled_mods, res.total_mods
            );
            if let Some(v) = res.game_version {
                println!("Game:       {v}");
            }
            0
        }
        Err(e) => {
            eprintln!("status: {e}");
            1
        }
    }
}

fn cmd_scan(args: &[String]) -> i32 {
    let mut json = false;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            other => {
                eprintln!("unknown scan argument: {other}");
                return 2;
            }
        }
    }

    match ops::run_scan() {
        Ok(res) if json => print_json(&res),
        Ok(res) => {
            println!(
                "scan: {} file conflict(s), {} object conflict(s) ({} simple), {} error(s), {} skipped mod(s) in {:.1}s",
                res.file_conflict_count, res.object_conflict_count, res.simple_object_count, res.error_count, res.skipped_mods_count, res.seconds
            );
            0
        }
        Err(e) => {
            eprintln!("scan: {e}");
            1
        }
    }
}

fn cmd_freshness(args: &[String]) -> i32 {
    let mut collection: Option<String> = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--collection" => {
                let Some(c) = it.next() else {
                    eprintln!("--collection requires a value");
                    return 2;
                };
                collection = Some(c.clone());
            }
            other => {
                eprintln!("unknown freshness argument: {other}");
                return 2;
            }
        }
    }

    match ops::freshness(collection.as_deref()) {
        Ok(res) => {
            if json {
                let _ = print_json(&res);
            } else {
                println!(
                    "freshness {}: {} merge(s) checked, {} drifted",
                    res.patch_root.display(),
                    res.merges_checked,
                    res.drifted_count
                );
                for d in &res.drifted {
                    println!("  - {}: {}", d.patch_file, d.reason);
                }
            }
            if res.is_fresh { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("freshness: {e}");
            1
        }
    }
}

fn cmd_rebuild(args: &[String]) -> i32 {
    let mut collection: Option<String> = None;
    let mut backup_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--collection" => {
                let Some(c) = it.next() else {
                    eprintln!("--collection requires a value");
                    return 2;
                };
                collection = Some(c.clone());
            }
            "--backup-dir" => {
                let Some(d) = it.next() else {
                    eprintln!("--backup-dir requires a value");
                    return 2;
                };
                backup_dir = Some(PathBuf::from(d));
            }
            "--dry-run" => dry_run = true,
            "--json" => json = true,
            other => {
                eprintln!("unknown rebuild argument: {other}");
                return 2;
            }
        }
    }

    match ops::rebuild(collection.as_deref(), backup_dir.as_deref(), dry_run) {
        Ok(res) => {
            if json {
                let _ = print_json(&res);
            } else {
                println!(
                    "rebuild {} ({}): {} merge(s), {} pick(s) updated, pinned_last={}, validate={}",
                    res.collection,
                    if res.dry_run { "dry-run" } else { "applied" },
                    res.merges_regenerated,
                    res.picks_updated,
                    res.pinned_last,
                    if res.validation.ok { "PASS" } else { "FAIL" }
                );
                if let Some(b) = &res.backup_path {
                    println!("  backup: {}", b.display());
                }
                if res.dry_run {
                    for w in &res.planned_writes {
                        println!("  plan: {w}");
                    }
                }
            }
            if res.validation.ok { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("rebuild: {e}");
            1
        }
    }
}

fn cmd_validate(args: &[String]) -> i32 {
    let mut patch_dir: Option<PathBuf> = None;
    let mut check_freshness = true;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--patch" => {
                let Some(p) = it.next() else {
                    eprintln!("--patch requires a value");
                    return 2;
                };
                patch_dir = Some(PathBuf::from(p));
            }
            "--no-freshness" => check_freshness = false,
            "--json" => json = true,
            other if !other.starts_with('-') && patch_dir.is_none() => patch_dir = Some(PathBuf::from(other)),
            other => {
                eprintln!("unknown validate argument: {other}");
                return 2;
            }
        }
    }

    match ops::validate_patch(patch_dir.as_deref(), check_freshness) {
        Ok(res) => {
            if json {
                let _ = print_json(&res);
            } else {
                println!(
                    "validate {}: {} script file(s), {} manifest merge(s)",
                    res.patch_root.display(),
                    res.files_checked,
                    res.merges_checked
                );
                for (heading, items) in [
                    ("Brace/syntax errors", &res.brace_errors),
                    ("Cross-file duplicate keys", &res.cross_file_duplicates),
                    ("Redundant single-source merges", &res.redundant_merges),
                    ("Stale/drifted prints", &res.stale_prints),
                    ("Intra-file duplicate keys (info)", &res.intra_file_duplicates),
                ] {
                    if !items.is_empty() {
                        println!("{heading} ({}):", items.len());
                        for item in items {
                            println!("  - {item}");
                        }
                    }
                }
                if !res.cross_file_conflicts.is_empty() {
                    println!("Cross-file sort-order detail ({}):", res.cross_file_conflicts.len());
                    for c in &res.cross_file_conflicts {
                        println!(
                            "  - {}/{}: [{}] ({}, winner: {}, full_copy_vs_targeted={})",
                            c.category,
                            c.key,
                            c.files.join(", "),
                            if c.fios { "FIOS" } else { "LIOS" },
                            c.sort_order_winner,
                            c.full_copy_vs_targeted
                        );
                    }
                }
                if res.ok {
                    println!("validate: PASS");
                } else {
                    eprintln!("validate: FAIL");
                }
            }
            if res.ok { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("validate: {e}");
            1
        }
    }
}

fn cmd_stash(args: &[String]) -> i32 {
    let mut collection: Option<String> = None;
    let mut json = false;
    let mut positional = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--collection" => {
                let Some(c) = it.next() else {
                    eprintln!("--collection requires a value");
                    return 2;
                };
                collection = Some(c.clone());
            }
            "--json" => json = true,
            other if other.starts_with('-') => {
                eprintln!("unknown stash argument: {other}");
                return 2;
            }
            other => positional.push(other.to_owned()),
        }
    }
    if positional.len() < 2 {
        eprintln!("usage: dmctl stash <set> <files...> [--collection NAME] [--json]");
        return 2;
    }
    let set = &positional[0];
    let files = &positional[1..];
    match ops::stash_files(set, files, collection.as_deref()) {
        Ok(res) if json => print_json(&res),
        Ok(res) => {
            println!("stashed {} file(s) into `{}` ({})", res.files.len(), res.set, res.staging_dir.display());
            0
        }
        Err(e) => {
            eprintln!("stash: {e}");
            1
        }
    }
}

fn cmd_restore(args: &[String]) -> i32 {
    let mut collection: Option<String> = None;
    let mut json = false;
    let mut set: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--collection" => {
                let Some(c) = it.next() else {
                    eprintln!("--collection requires a value");
                    return 2;
                };
                collection = Some(c.clone());
            }
            "--json" => json = true,
            other if other.starts_with('-') => {
                eprintln!("unknown restore argument: {other}");
                return 2;
            }
            other if set.is_none() => set = Some(other.to_owned()),
            other => {
                eprintln!("unexpected restore argument: {other}");
                return 2;
            }
        }
    }
    let Some(set) = set else {
        eprintln!("usage: dmctl restore <set> [--collection NAME] [--json]");
        return 2;
    };
    match ops::restore_files(&set, collection.as_deref()) {
        Ok(res) if json => print_json(&res),
        Ok(res) => {
            println!(
                "restored {} file(s) from `{}` to {}",
                res.restored_files.len(),
                res.set,
                res.patch_root.display()
            );
            0
        }
        Err(e) => {
            eprintln!("restore: {e}");
            1
        }
    }
}

fn cmd_crash(args: &[String]) -> i32 {
    let Some(dir) = args.first() else {
        eprintln!("usage: dmctl crash <crash-dir>");
        return 2;
    };
    match ops::crash_parse(std::path::Path::new(dir)) {
        Ok(res) => print_json(&res),
        Err(e) => {
            eprintln!("crash: {e}");
            1
        }
    }
}

//! Offline chat-history maintenance: aging, per-row limits, byte trimming,
//! aux ring buffer, blob GC and aux-run TTL.
//!
//! Usage:
//!   multicc-chat-history-maintenance --data-dir <data> --backup-dir <dir>
//!   multicc-chat-history-maintenance --root <data/chat_history> --session <id>
//!
//! Output is one JSON report on stdout. Every rewrite is atomic and idempotent;
//! pass `--backup-dir` to keep a copy of each transcript before it changes.

use multicc_core::chat_history_maintenance::{
    maintain_all, now_millis, prune_aux_runs, Options, DEFAULT_AUX_KEEP, DEFAULT_AUX_RUN_TTL,
    DEFAULT_KEEP_RECENT_ROWS, DEFAULT_MAX_SESSION_BYTES,
};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, UNIX_EPOCH};

struct Args {
    root: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    sessions: Vec<String>,
    aux_keep: usize,
    max_bytes: u64,
    keep_recent: usize,
    warm_days: u64,
    cold_days: u64,
    externalize: bool,
    backup_dir: Option<PathBuf>,
    aux_runs_dir: Option<PathBuf>,
    aux_runs_ttl_days: u64,
    gc_only: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            root: None,
            data_dir: None,
            sessions: Vec::new(),
            aux_keep: DEFAULT_AUX_KEEP,
            max_bytes: DEFAULT_MAX_SESSION_BYTES,
            keep_recent: DEFAULT_KEEP_RECENT_ROWS,
            warm_days: 7,
            cold_days: 30,
            externalize: false,
            backup_dir: None,
            aux_runs_dir: None,
            aux_runs_ttl_days: DEFAULT_AUX_RUN_TTL.as_secs() / (24 * 60 * 60),
            gc_only: false,
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let mut value = || iter.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--root" => args.root = Some(PathBuf::from(value()?)),
            "--data-dir" => args.data_dir = Some(PathBuf::from(value()?)),
            "--session" => args.sessions.push(value()?),
            "--aux-keep" => args.aux_keep = value()?.parse().map_err(|_| "bad --aux-keep")?,
            "--max-bytes" => args.max_bytes = value()?.parse().map_err(|_| "bad --max-bytes")?,
            "--keep-recent" => {
                args.keep_recent = value()?.parse().map_err(|_| "bad --keep-recent")?
            }
            "--warm-days" => args.warm_days = value()?.parse().map_err(|_| "bad --warm-days")?,
            "--cold-days" => args.cold_days = value()?.parse().map_err(|_| "bad --cold-days")?,
            "--externalize" => args.externalize = true,
            "--backup-dir" => args.backup_dir = Some(PathBuf::from(value()?)),
            "--aux-runs-dir" => args.aux_runs_dir = Some(PathBuf::from(value()?)),
            "--aux-runs-ttl-days" => {
                args.aux_runs_ttl_days = value()?.parse().map_err(|_| "bad --aux-runs-ttl-days")?
            }
            "--gc-only" => args.gc_only = true,
            "--help" | "-h" => {
                return Err("usage: multicc-chat-history-maintenance --data-dir <data> \
                    [--session <id>] [--aux-keep N] [--max-bytes N] [--keep-recent N] \
                    [--warm-days N] [--cold-days N] [--externalize] [--backup-dir <dir>] \
                    [--aux-runs-dir <dir>] [--aux-runs-ttl-days N] [--gc-only]"
                    .into())
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let root = match (&args.root, &args.data_dir) {
        (Some(root), _) => root.clone(),
        (None, Some(data)) => data.join("chat_history"),
        (None, None) => {
            eprintln!("provide --root <chat_history dir> or --data-dir <data dir>");
            return ExitCode::from(2);
        }
    };
    let now_ms = now_millis();
    let options = Options {
        now_ms,
        warm_after_days: args.warm_days,
        cold_after_days: args.cold_days,
        aux_keep: args.aux_keep,
        max_session_bytes: args.max_bytes,
        keep_recent_rows: args.keep_recent,
        externalize: args.externalize,
        backup_dir: args.backup_dir.clone(),
    };
    if args.gc_only {
        let now = UNIX_EPOCH + Duration::from_millis(now_ms.max(0) as u64);
        let gc = multicc_core::chat_history_blob::gc(
            &root,
            now,
            multicc_core::chat_history_blob::DEFAULT_BLOB_TTL,
        );
        let report = multicc_core::chat_history_maintenance::RunReport {
            blobs: Some(multicc_core::chat_history_maintenance::BlobReport {
                scanned: gc.scanned,
                referenced: gc.referenced,
                removed: gc.removed,
                failed: gc.failed,
            }),
            ..Default::default()
        };
        return print_report(report);
    }
    let mut report = match maintain_all(&root, &args.sessions, &options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("maintenance failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(dir) = &args.aux_runs_dir {
        let ttl = Duration::from_secs(args.aux_runs_ttl_days.saturating_mul(24 * 60 * 60));
        let now = UNIX_EPOCH + Duration::from_millis(now_ms.max(0) as u64);
        report.aux_runs_removed = prune_aux_runs(dir, now, ttl);
    }
    print_report(report)
}

fn print_report(report: multicc_core::chat_history_maintenance::RunReport) -> ExitCode {
    match serde_json::to_string_pretty(&report) {
        Ok(body) => {
            println!("{body}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("cannot render report: {error}");
            ExitCode::FAILURE
        }
    }
}

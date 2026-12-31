//! A backup job: its task, its passes, its status.

use super::guard::{GroupCount, RECENT_DAYS, allowed_deletes, group_of};
use super::paths::{
    MANIFEST, SUFFIXES, config_path, database_path, image_path, segment_start_ms, video_path,
    with_origin,
};
use super::plan::{in_window, next_window_start, window_start};
use super::rate::RateLimit;
use super::send::{SendOutcome, Worker, send_file};
use crate::ledger::Ledger;
use crate::sources::{CameraSource, Sources};
use crate::status::JobStatus;
use crate::target::{Target, TargetError, TargetErrorKind, body_from_bytes, read_body};
use crate::{Encoding, MasterKey, WrappedKey};
use rustnvr_core::config::{BackupJob, BackupMode, BackupRetention, Compression};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Finished segments waiting to be sent (instant mode); beyond, they are
/// taken by the next full pass.
const SEGMENT_QUEUE: usize = 256;
const COMMAND_QUEUE: usize = 64;
/// Instant mode: configuration, database, pictures and deletions…
const LIGHT_EVERY: Duration = Duration::from_secs(600);
/// … and every recording compared once a day.
const FULL_EVERY: Duration = Duration::from_secs(86_400);
const FIRST_RETRY: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(1_800);
/// Deletions made by one pass at most.
const DELETES_PER_PASS: u32 = 5_000;
const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
/// Folder and names of the automatic backups of the configuration made
/// before the backup jobs (kept for the job that took them over).
const LEGACY_FOLDER: &str = ".rustnvr-backups";
const LEGACY_PREFIX: &str = ".rustnvr-backups/rustnvr-config-";

/// What a job is.
#[derive(Clone, Debug)]
pub struct JobSpec {
    /// Identifier of the job.
    pub id: String,
    /// Name of the installation on the target.
    pub origin: String,
    /// Its settings.
    pub config: BackupJob,
    /// The master key (required when the job encrypts).
    pub key: Option<MasterKey>,
    /// The passphrase, to wrap the key in the manifest.
    pub passphrase: Option<String>,
}

enum Command {
    RunNow,
    Confirm,
    Deleted {
        destination: String,
        paths: Vec<PathBuf>,
    },
}

/// A running job.
pub struct JobHandle {
    segments: mpsc::Sender<(String, PathBuf)>,
    commands: mpsc::Sender<Command>,
    missed: Arc<AtomicBool>,
    status: watch::Receiver<JobStatus>,
}

/// What a manifest holds.
#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    origin: String,
    rustnvr: String,
    created_ms: i64,
    key: Option<WrappedKey>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Database,
    Video,
    Image,
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn stamp_now() -> String {
    jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string()
}

/// Time of a `YYYYMMDD-HHMMSS` stamp (local time) found after `prefix`.
fn stamp_ms(name: &str, prefix: &str) -> Option<i64> {
    let stamp = name.rsplit('/').next()?.strip_prefix(prefix)?.get(..15)?;
    let dt = jiff::civil::DateTime::strptime("%Y%m%d-%H%M%S", stamp).ok()?;
    Some(
        dt.to_zoned_datetime(jiff::tz::TimeZone::system())
            .ok()?
            .timestamp()
            .as_millisecond(),
    )
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A finished segment on the disk.
struct LocalSegment {
    file: String,
    start_ms: i64,
    end_ms: i64,
    bytes: u64,
}

/// Days of `<root>/<camera>`, newest first, each with its segments, newest
/// first. Blocking.
fn local_days(dir: &Path) -> Vec<(String, Vec<LocalSegment>)> {
    let Ok(days) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, Vec<LocalSegment>)> = days
        .flatten()
        .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|d| {
            let day = d.file_name().to_str()?.to_owned();
            if day.starts_with('.') {
                return None;
            }
            let mut segs: Vec<LocalSegment> = std::fs::read_dir(d.path())
                .ok()?
                .flatten()
                .filter_map(|f| {
                    let file = f.file_name().to_str()?.to_owned();
                    let start_ms = segment_start_ms(&file)?;
                    let meta = f.metadata().ok().filter(|m| m.is_file())?;
                    Some(LocalSegment {
                        file,
                        start_ms,
                        end_ms: mtime_ms(&meta).max(start_ms),
                        bytes: meta.len(),
                    })
                })
                .collect();
            segs.sort_by(|a, b| b.file.cmp(&a.file));
            Some((day, segs))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

/// Whether `<root>/<camera>` holds a finished segment. Blocking.
fn has_segments(dir: &Path) -> bool {
    local_days(dir).iter().any(|(_, s)| !s.is_empty())
}

/// Files under `root` (dot folders, `.part` and `.tmp` left out), as
/// `(relative path, bytes, mtime)`. Blocking.
fn local_files(root: &Path) -> Vec<(String, u64, i64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') || name.ends_with(".part") || name.ends_with(".tmp") {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                stack.push(e.path());
            } else if meta.is_file()
                && let Ok(rel) = e.path().strip_prefix(root)
            {
                let parts: Option<Vec<&str>> = rel.iter().map(|p| p.to_str()).collect();
                if let Some(parts) = parts {
                    out.push((parts.join("/"), meta.len(), mtime_ms(&meta)));
                }
            }
        }
    }
    out
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

fn other(e: String) -> TargetError {
    TargetError::other(e)
}

struct Job {
    spec: JobSpec,
    target: Arc<dyn Target>,
    ledger: Arc<dyn Ledger>,
    sources: Arc<dyn Sources>,
    worker: Worker,
    status: watch::Sender<JobStatus>,
    missed: Arc<AtomicBool>,
    manifest_ok: bool,
    confirmed: bool,
    /// Bytes sent during the current pass.
    pass_bytes: u64,
}

impl JobHandle {
    /// Starts a job; it runs until `cancel`.
    pub fn spawn(
        spec: JobSpec,
        target: Arc<dyn Target>,
        ledger: Arc<dyn Ledger>,
        sources: Arc<dyn Sources>,
        cancel: CancellationToken,
    ) -> std::io::Result<Self> {
        let rate = Arc::new(RateLimit::new(
            spec.config.max_kbps.map(|k| u64::from(k) * 1_000),
        ));
        let worker = Worker::spawn(&spec.id, rate)?;
        let (seg_tx, seg_rx) = mpsc::channel(SEGMENT_QUEUE);
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_QUEUE);
        let (status_tx, status_rx) = watch::channel(JobStatus::default());
        let missed = Arc::new(AtomicBool::new(false));
        let job = Job {
            spec,
            target,
            ledger,
            sources,
            worker,
            status: status_tx,
            missed: missed.clone(),
            manifest_ok: false,
            confirmed: false,
            pass_bytes: 0,
        };
        tokio::spawn(job.run(seg_rx, cmd_rx, cancel));
        Ok(Self {
            segments: seg_tx,
            commands: cmd_tx,
            missed,
            status: status_rx,
        })
    }

    /// A segment of `camera` was finished at `path` (instant mode: sent
    /// at once). `false`: the queue is full, the next full pass takes it.
    pub fn offer_segment(&self, camera: &str, path: PathBuf) -> bool {
        let queued = self.segments.try_send((camera.to_owned(), path)).is_ok();
        if !queued {
            self.missed.store(true, Ordering::Relaxed);
        }
        queued
    }

    /// The retention of `destination` deleted `paths`.
    pub fn retention_deleted(&self, destination: &str, paths: Vec<PathBuf>) {
        let _ = self.commands.try_send(Command::Deleted {
            destination: destination.to_owned(),
            paths,
        });
    }

    /// A full pass now, even outside the window.
    pub fn run_now(&self) {
        let _ = self.commands.try_send(Command::RunNow);
    }

    /// Lets the next pass make the deletions blocked as too many, and
    /// starts it.
    pub fn confirm_deletes(&self) {
        let _ = self.commands.try_send(Command::Confirm);
    }

    /// The state of the job.
    pub fn status(&self) -> watch::Receiver<JobStatus> {
        self.status.clone()
    }
}

impl Job {
    fn config(&self) -> &BackupJob {
        &self.spec.config
    }

    fn scheduled(&self) -> bool {
        self.config().mode == BackupMode::Scheduled
    }

    fn origin_prefix(&self) -> String {
        if self.config().legacy {
            format!("{LEGACY_FOLDER}/")
        } else {
            format!("{}/", self.spec.origin)
        }
    }

    fn remote(&self, rel: &str) -> String {
        with_origin(&self.spec.origin, rel)
    }

    fn encoding(&self, kind: Kind) -> Encoding {
        let c = self.config();
        Encoding {
            compress: match c.compression {
                Compression::Off => false,
                Compression::Auto => kind == Kind::Database,
                Compression::Strong => true,
            },
            key: if c.encrypt {
                self.spec.key.clone()
            } else {
                None
            },
        }
    }

    fn update(&self, f: impl FnOnce(&mut JobStatus)) {
        self.status.send_modify(f);
    }

    fn wanted_camera(&self, camera: &str) -> bool {
        self.config()
            .cameras
            .as_ref()
            .is_none_or(|c| c.iter().any(|x| x == camera))
    }

    fn still_in_window(&self, forced: bool) -> bool {
        if forced || !self.scheduled() {
            return true;
        }
        self.config()
            .schedule
            .as_ref()
            .is_some_and(|s| in_window(s, &jiff::ZonedDateTime::now()))
    }

    async fn run(
        mut self,
        mut segments: mpsc::Receiver<(String, PathBuf)>,
        mut commands: mpsc::Receiver<Command>,
        cancel: CancellationToken,
    ) {
        let scheduled = self.scheduled();
        let mut next_full = (!scheduled).then(Instant::now);
        let mut next_light = Instant::now() + LIGHT_EVERY;
        let mut retry: Option<(Instant, Duration)> = None;
        // Scheduled: the window whose pass is done.
        let mut done_window: Option<jiff::Timestamp> = None;
        loop {
            let (due, due_ms) = self.next_due(next_full, next_light, retry, done_window);
            self.update(|s| s.next_pass_ms = due_ms);
            let sleep = due.map_or(Duration::from_secs(3_600), |d| {
                d.saturating_duration_since(Instant::now())
            });
            let pass: Option<(bool, bool)> = tokio::select! {
                () = cancel.cancelled() => return,
                Some((camera, path)) = segments.recv(), if !scheduled => {
                    if let Err(e) = self.send_offered(&camera, path).await {
                        self.fail(&e);
                        retry.get_or_insert((Instant::now() + FIRST_RETRY, FIRST_RETRY));
                    }
                    None
                }
                Some(cmd) = commands.recv() => match cmd {
                    Command::RunNow => Some((true, true)),
                    Command::Confirm => {
                        self.confirmed = true;
                        Some((false, true))
                    }
                    Command::Deleted { destination, paths } => {
                        self.note_deleted(&destination, &paths).await;
                        None
                    }
                },
                () = tokio::time::sleep(sleep) => {
                    let now = Instant::now();
                    let full = retry.is_some_and(|(at, _)| at <= now)
                        || next_full.is_some_and(|at| at <= now)
                        || scheduled
                        || self.missed.swap(false, Ordering::Relaxed);
                    Some((full, false))
                }
            };
            let Some((full, forced)) = pass else {
                continue;
            };
            let window = if scheduled && !forced {
                self.config()
                    .schedule
                    .as_ref()
                    .and_then(|s| window_start(s, &jiff::ZonedDateTime::now()))
            } else {
                None
            };
            if scheduled && !forced && window.is_none() {
                continue;
            }
            match self.pass(full, forced).await {
                Ok(complete) => {
                    retry = None;
                    next_light = Instant::now() + LIGHT_EVERY;
                    if full && !scheduled {
                        next_full = Some(Instant::now() + FULL_EVERY);
                    }
                    if complete && let Some(w) = window {
                        done_window = Some(w.timestamp());
                    }
                }
                Err(_) => {
                    let wait = retry.map_or(FIRST_RETRY, |(_, w)| (w * 2).min(MAX_RETRY));
                    retry = Some((Instant::now() + wait, wait));
                }
            }
        }
    }

    /// When the next pass is due (and as milliseconds since the epoch).
    fn next_due(
        &self,
        next_full: Option<Instant>,
        next_light: Instant,
        retry: Option<(Instant, Duration)>,
        done_window: Option<jiff::Timestamp>,
    ) -> (Option<Instant>, Option<i64>) {
        let to_ms = |i: Instant| {
            let ahead = i.saturating_duration_since(Instant::now());
            now_ms() + i64::try_from(ahead.as_millis()).unwrap_or(i64::MAX / 2)
        };
        if self.scheduled() {
            let Some(s) = self.config().schedule.as_ref() else {
                return (None, None);
            };
            let now = jiff::ZonedDateTime::now();
            if let Some((at, _)) = retry
                && in_window(s, &now)
            {
                return (Some(at), Some(to_ms(at)));
            }
            if let Some(start) = window_start(s, &now)
                && done_window != Some(start.timestamp())
            {
                return (Some(Instant::now()), Some(now_ms()));
            }
            let next = next_window_start(s, &now);
            let ms = next.as_ref().map(|z| z.timestamp().as_millisecond());
            let at = ms.map(|m| {
                Instant::now()
                    + Duration::from_millis(u64::try_from((m - now_ms()).max(0)).unwrap_or(0))
            });
            return (at, ms);
        }
        let mut at = next_light;
        if let Some(f) = next_full {
            at = at.min(f);
        }
        if let Some((r, _)) = retry {
            at = at.min(r);
        }
        (Some(at), Some(to_ms(at)))
    }

    fn fail(&self, e: &TargetError) {
        let message = e.message.clone();
        self.update(|s| s.last_error = Some(message));
    }

    /// One pass: `full` compares every recording. Returns whether it went
    /// to its end (a scheduled pass stops with its window).
    async fn pass(&mut self, full: bool, forced: bool) -> Result<bool, TargetError> {
        self.update(|s| s.running = true);
        self.pass_bytes = 0;
        let started = Instant::now();
        let result = self.pass_steps(full, forced).await;
        let totals = self
            .ledger
            .totals(&self.origin_prefix())
            .await
            .unwrap_or_default();
        let free = self.target.free_bytes().await;
        let unbackable = self.sources.unbackable().await;
        let secs = started.elapsed().as_secs_f64().max(0.001);
        let rate = (self.pass_bytes as f64 / secs) as u64;
        let at = now_ms();
        self.confirmed = false;
        let outcome = match &result {
            Ok(_) => None,
            Err(e) => Some(e.message.clone()),
        };
        if let Some(e) = &outcome {
            tracing::warn!(job = %self.spec.id, error = %e, "backup pass failed");
        }
        self.update(|s| {
            s.running = false;
            s.passes += 1;
            s.last_pass_ms = Some(at);
            if outcome.is_none() {
                s.last_success_ms = Some(at);
            }
            s.last_error = outcome;
            s.sent_files = totals.0;
            s.sent_bytes = totals.1;
            s.free_bytes = free;
            s.unbackable = unbackable;
            if self.pass_bytes > 0 {
                s.rate_bps = rate;
            }
        });
        result
    }

    async fn pass_steps(&mut self, full: bool, forced: bool) -> Result<bool, TargetError> {
        let c = self.config().clone();
        if c.encrypt && self.spec.key.is_none() {
            return Err(TargetError::other(
                "pas de clé de chiffrement : enregistrez la phrase secrète",
            ));
        }
        self.manifest().await?;
        if c.contents.config {
            self.config_step().await?;
        }
        if c.contents.database {
            self.database_step().await?;
        }
        let mut complete = true;
        if full && c.contents.videos {
            complete = self.videos_step(forced).await?;
        }
        if c.contents.images && self.still_in_window(forced) {
            self.images_step().await?;
        }
        self.deletions().await?;
        Ok(complete)
    }

    /// Writes the manifest when missing, or when the passphrase changed.
    async fn manifest(&mut self) -> Result<(), TargetError> {
        if self.manifest_ok || self.config().legacy {
            return Ok(());
        }
        let path = self.remote(MANIFEST);
        let current: Option<Manifest> = match self.target.get(&path).await {
            Ok(body) => read_body(body)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok()),
            Err(e) if e.kind == TargetErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let wrapped_ok = match (&current, &self.spec.passphrase, &self.spec.key) {
            (Some(m), Some(pass), Some(_)) => {
                let (pass, key) = (pass.clone(), m.key.clone());
                blocking(move || key.is_some_and(|k| k.unwrap(&pass).is_ok()))
                    .await
                    .unwrap_or(false)
            }
            (Some(_), _, None) => true,
            _ => false,
        };
        if !wrapped_ok {
            let key = match (&self.spec.key, &self.spec.passphrase) {
                (Some(k), Some(p)) => {
                    let (k, p) = (k.clone(), p.clone());
                    blocking(move || k.wrap(&p).ok()).await.flatten()
                }
                _ => None,
            };
            let manifest = Manifest {
                format: 1,
                origin: self.spec.origin.clone(),
                rustnvr: rustnvr_core::release_version().to_owned(),
                created_ms: now_ms(),
                key,
            };
            let data = serde_json::to_vec_pretty(&manifest).map_err(|e| other(e.to_string()))?;
            self.target.put(&path, body_from_bytes(data.into())).await?;
        }
        self.manifest_ok = true;
        Ok(())
    }

    fn digest_file(&self) -> PathBuf {
        self.sources
            .scratch_dir()
            .join(format!(".{}.config-digest", self.spec.id))
    }

    /// The configuration, when it changed (or every `config_every_days`),
    /// then the oldest beyond `keep_configs` deleted.
    async fn config_step(&mut self) -> Result<(), TargetError> {
        let c = self.config().clone();
        let (prefix, name_prefix) = if c.legacy {
            (LEGACY_PREFIX.to_owned(), "rustnvr-config-")
        } else {
            (self.remote("config/"), "rustnvr-config-")
        };
        let mut existing: Vec<String> = self
            .target
            .list(&prefix)
            .await?
            .into_iter()
            .map(|e| e.path)
            .filter(|p| p.ends_with(".rnvrbak"))
            .collect();
        existing.sort();
        let newest_ms = existing.last().and_then(|p| stamp_ms(p, name_prefix));
        let digest = self.sources.config_digest().await.map_err(other)?;
        let digest_file = self.digest_file();
        let due = match c.config_every_days {
            None => {
                let file = digest_file.clone();
                let last = blocking(move || std::fs::read(file).ok()).await.flatten();
                existing.is_empty() || last.as_deref() != Some(digest.as_slice())
            }
            Some(days) => {
                newest_ms.is_none_or(|t| now_ms() >= t + i64::from(days) * DAY_MS - HOUR_MS)
            }
        };
        if due {
            let data = self.sources.config_backup().await.map_err(other)?;
            let stamp = stamp_now();
            let path = if c.legacy {
                format!("{LEGACY_PREFIX}{stamp}.rnvrbak")
            } else {
                self.remote(&config_path(&stamp))
            };
            self.pass_bytes += data.len() as u64;
            self.target.put(&path, body_from_bytes(data.into())).await?;
            let file = digest_file;
            blocking(move || {
                if let Some(dir) = file.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(file, digest);
            })
            .await;
            if !existing.contains(&path) {
                existing.push(path);
            }
            existing.sort();
        }
        let extra = existing
            .len()
            .saturating_sub(c.keep_configs.max(1) as usize);
        for old in existing.into_iter().take(extra) {
            self.target.delete(&old).await?;
        }
        Ok(())
    }

    /// A copy of the database every `database_every_hours`, the oldest
    /// beyond `keep_databases` deleted.
    async fn database_step(&mut self) -> Result<(), TargetError> {
        let c = self.config().clone();
        let prefix = self.remote("db/");
        let mut existing: Vec<String> = self
            .target
            .list(&prefix)
            .await?
            .into_iter()
            .map(|e| e.path)
            .collect();
        existing.sort();
        let newest = existing.last().and_then(|p| stamp_ms(p, "rustnvr-db-"));
        let due = newest.is_none_or(|t| {
            now_ms() >= t + i64::from(c.database_every_hours) * HOUR_MS - 5 * 60_000
        });
        if due {
            let stamp = stamp_now();
            let scratch = self.sources.scratch_dir();
            let local = scratch.join(format!("{}-{stamp}.sqlite", self.spec.id));
            let prepare = local.clone();
            blocking(move || {
                let _ = std::fs::create_dir_all(&scratch);
                let _ = std::fs::remove_file(&prepare);
            })
            .await;
            self.sources
                .database_snapshot(local.clone())
                .await
                .map_err(other)?;
            let enc = self.encoding(Kind::Database);
            let path = self.remote(&database_path(&stamp, &enc));
            let sent = send_file(
                self.target.as_ref(),
                self.ledger.as_ref(),
                &self.worker,
                &local,
                &path,
                &enc,
                Some(now_ms()),
            )
            .await;
            let cleanup = local.clone();
            blocking(move || std::fs::remove_file(cleanup)).await;
            if let SendOutcome::Sent(n) = sent? {
                self.pass_bytes += n;
            }
            existing.push(path);
            existing.sort();
        }
        let extra = existing
            .len()
            .saturating_sub(c.keep_databases.max(1) as usize);
        for old in existing.into_iter().take(extra) {
            self.target.delete(&old).await?;
            self.ledger.deleted(&old).await.map_err(other)?;
        }
        Ok(())
    }

    async fn source_of(&self, camera: &str) -> Option<CameraSource> {
        self.sources
            .cameras()
            .await
            .into_iter()
            .find(|s| s.camera == camera)
    }

    /// Whether a local segment is too old for a job keeping N days.
    fn beyond_days(&self, start_ms: i64) -> bool {
        match self.config().retention {
            BackupRetention::Days { days } => start_ms < now_ms() - i64::from(days) * DAY_MS,
            _ => false,
        }
    }

    async fn send_segment(
        &mut self,
        src: &CameraSource,
        day: &str,
        seg: &LocalSegment,
    ) -> Result<(), TargetError> {
        if self.config().only_events
            && !self
                .sources
                .events_overlap(&src.camera, seg.start_ms, seg.end_ms)
                .await
        {
            return Ok(());
        }
        let enc = self.encoding(Kind::Video);
        let remote = self.remote(&video_path(&src.camera, day, &seg.file, &enc));
        let local = src.root.join(&src.camera).join(day).join(&seg.file);
        match send_file(
            self.target.as_ref(),
            self.ledger.as_ref(),
            &self.worker,
            &local,
            &remote,
            &enc,
            Some(seg.start_ms),
        )
        .await
        {
            Ok(SendOutcome::Sent(n)) => {
                self.pass_bytes += n;
                self.update(|s| {
                    s.sent_files += 1;
                    s.sent_bytes += n;
                });
                Ok(())
            }
            Ok(SendOutcome::AlreadyThere) => Ok(()),
            // Deleted meanwhile (retention).
            Err(e) if e.kind == TargetErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// A segment just finished (instant mode).
    async fn send_offered(&mut self, camera: &str, path: PathBuf) -> Result<(), TargetError> {
        if !self.config().contents.videos || !self.wanted_camera(camera) {
            return Ok(());
        }
        let Some(src) = self.source_of(camera).await else {
            return Ok(());
        };
        if src.problem.is_some() || !path.starts_with(src.root.join(camera)) {
            return Ok(());
        }
        let (Some(file), Some(day)) = (
            path.file_name().and_then(|f| f.to_str()).map(str::to_owned),
            path.parent()
                .and_then(Path::file_name)
                .and_then(|d| d.to_str())
                .map(str::to_owned),
        ) else {
            return Ok(());
        };
        let Some(start_ms) = segment_start_ms(&file) else {
            return Ok(());
        };
        let bytes = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
        self.manifest().await?;
        let seg = LocalSegment {
            file,
            start_ms,
            end_ms: now_ms(),
            bytes,
        };
        self.send_segment(&src, &day, &seg).await?;
        self.update(|s| s.last_error = None);
        Ok(())
    }

    /// Every recording compared with the ledger, the newest first.
    async fn videos_step(&mut self, forced: bool) -> Result<bool, TargetError> {
        let sources: Vec<CameraSource> = self
            .sources
            .cameras()
            .await
            .into_iter()
            .filter(|s| self.wanted_camera(&s.camera) && s.problem.is_none())
            .collect();
        let enc = self.encoding(Kind::Video);
        // What is missing, by camera and day.
        let mut todo: Vec<(CameraSource, String, Vec<LocalSegment>)> = Vec::new();
        let (mut files, mut bytes, mut oldest) = (0u64, 0u64, None::<i64>);
        for src in sources {
            let dir = src.root.join(&src.camera);
            let days = blocking(move || local_days(&dir)).await.unwrap_or_default();
            for (day, segs) in days {
                let prefix = self.remote(&format!("videos/{}/{day}/", src.camera));
                let sent = self.ledger.sent_under(&prefix).await.map_err(other)?;
                let missing: Vec<LocalSegment> = segs
                    .into_iter()
                    .filter(|s| !self.beyond_days(s.start_ms))
                    .filter(|s| {
                        let remote = self.remote(&video_path(&src.camera, &day, &s.file, &enc));
                        sent.get(&remote) != Some(&s.bytes)
                    })
                    .collect();
                for s in &missing {
                    files += 1;
                    bytes += s.bytes;
                    oldest = Some(oldest.map_or(s.start_ms, |o: i64| o.min(s.start_ms)));
                }
                if !missing.is_empty() {
                    todo.push((src.clone(), day, missing));
                }
            }
        }
        self.update(|s| {
            s.pending_files = files;
            s.pending_bytes = bytes;
            s.oldest_pending_ms = oldest;
        });
        for (src, day, segs) in todo {
            for seg in segs {
                if !self.still_in_window(forced) {
                    return Ok(false);
                }
                self.send_segment(&src, &day, &seg).await?;
                self.update(|s| {
                    s.pending_files = s.pending_files.saturating_sub(1);
                    s.pending_bytes = s.pending_bytes.saturating_sub(seg.bytes);
                });
            }
        }
        self.update(|s| s.oldest_pending_ms = None);
        Ok(true)
    }

    /// Pictures: sent when new; with « follow », those gone from the disk
    /// are deleted from the backup (guarded like the recordings).
    async fn images_step(&mut self) -> Result<(), TargetError> {
        let enc = self.encoding(Kind::Image);
        for (kind, root) in self.sources.image_roots() {
            let walk = root.clone();
            let local = blocking(move || local_files(&walk))
                .await
                .unwrap_or_default();
            let prefix = self.remote(&format!("images/{kind}/"));
            let sent = self.ledger.sent_under(&prefix).await.map_err(other)?;
            let mut present = HashSet::new();
            for (rel, size, mtime) in &local {
                if self.beyond_days(*mtime) {
                    continue;
                }
                let remote = self.remote(&image_path(&kind, rel, &enc));
                present.insert(remote.clone());
                if sent.get(&remote) == Some(size) {
                    continue;
                }
                match send_file(
                    self.target.as_ref(),
                    self.ledger.as_ref(),
                    &self.worker,
                    &root.join(rel),
                    &remote,
                    &enc,
                    Some(*mtime),
                )
                .await
                {
                    Ok(SendOutcome::Sent(n)) => self.pass_bytes += n,
                    Ok(SendOutcome::AlreadyThere) => {}
                    Err(e) if e.kind == TargetErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            if self.config().retention == BackupRetention::Follow && !local.is_empty() {
                let gone: Vec<String> = sent
                    .keys()
                    .filter(|p| !present.contains(*p))
                    .filter(|p| {
                        // Same picture under another encoding is not gone.
                        let base = SUFFIXES.iter().fold(p.as_str(), |b, s| {
                            if s.is_empty() {
                                b
                            } else {
                                b.strip_suffix(s).unwrap_or(b)
                            }
                        });
                        !present.iter().any(|q| q.starts_with(base))
                    })
                    .cloned()
                    .collect();
                self.ledger
                    .add_deletes(&gone, now_ms())
                    .await
                    .map_err(other)?;
            }
        }
        Ok(())
    }

    /// The retention of the server deleted `paths` of `destination`.
    async fn note_deleted(&mut self, destination: &str, paths: &[PathBuf]) {
        if self.config().retention != BackupRetention::Follow || !self.config().contents.videos {
            return;
        }
        let sources = self.sources.cameras().await;
        let mut remote = Vec::new();
        for p in paths {
            let Some(src) = sources
                .iter()
                .find(|s| s.destination == destination && p.starts_with(s.root.join(&s.camera)))
            else {
                continue;
            };
            let (Some(file), Some(day)) = (
                p.file_name().and_then(|f| f.to_str()),
                p.parent()
                    .and_then(Path::file_name)
                    .and_then(|d| d.to_str()),
            ) else {
                continue;
            };
            for suffix in SUFFIXES {
                remote.push(self.remote(&format!("videos/{}/{day}/{file}{suffix}", src.camera)));
            }
        }
        if let Err(e) = self.ledger.add_deletes(&remote, now_ms()).await {
            tracing::warn!(job = %self.spec.id, error = %e, "backup: deletions not recorded");
        }
    }

    /// Deletions due: those of the retention (« follow »), those beyond the
    /// days kept or the largest size; checked by the guards.
    async fn deletions(&mut self) -> Result<(), TargetError> {
        let c = self.config().clone();
        let now = now_ms();
        let follow: Vec<String> = if c.retention == BackupRetention::Follow {
            self.ledger
                .pending_deletes(DELETES_PER_PASS)
                .await
                .map_err(other)?
        } else {
            Vec::new()
        };
        let mut own: Vec<String> = Vec::new();
        if let BackupRetention::Days { days } = c.retention {
            let before = now - i64::from(days) * DAY_MS;
            for prefix in ["videos/", "images/"] {
                own.extend(
                    self.ledger
                        .sent_before(&self.remote(prefix), before)
                        .await
                        .map_err(other)?,
                );
            }
        }
        if let Some(gb) = c.max_size_gb {
            let max = u64::from(gb) * 1_000_000_000;
            let prefix = self.remote("videos/");
            let (_, total) = self.ledger.totals(&prefix).await.map_err(other)?;
            if total > max {
                let mut over = total - max;
                for (p, b) in self
                    .ledger
                    .sent_oldest(&prefix, DELETES_PER_PASS)
                    .await
                    .map_err(other)?
                {
                    if over == 0 {
                        break;
                    }
                    over = over.saturating_sub(b);
                    if !own.contains(&p) {
                        own.push(p);
                    }
                }
            }
        }
        if follow.is_empty() && own.is_empty() {
            self.update(|s| s.deletes_blocked = None);
            return Ok(());
        }
        // Counts of the groups, health of the sources.
        let mut counts: HashMap<String, GroupCount> = HashMap::new();
        for p in follow.iter().chain(own.iter()) {
            let Some(g) = group_of(&self.spec.origin, p) else {
                continue;
            };
            if counts.contains_key(&g) {
                continue;
            }
            let remote = self.ledger.totals(&g).await.map_err(other)?.0;
            let recent = self
                .ledger
                .sent_since(&g, now - RECENT_DAYS * DAY_MS)
                .await
                .map_err(other)?;
            counts.insert(g, GroupCount { remote, recent });
        }
        let mut healthy: HashMap<String, bool> = HashMap::new();
        for src in self.sources.cameras().await {
            let ok = src.problem.is_none() && {
                let dir = src.root.join(&src.camera);
                blocking(move || has_segments(&dir)).await.unwrap_or(false)
            };
            healthy.insert(src.camera, ok);
        }
        let mut blocked = Vec::new();
        let mut allowed = Vec::new();
        for (list, is_follow) in [(&follow, true), (&own, false)] {
            match allowed_deletes(
                &self.spec.origin,
                list,
                &counts,
                &healthy,
                is_follow,
                self.confirmed,
            ) {
                Ok(v) => allowed.extend(v),
                Err(e) => blocked.push(e),
            }
        }
        for p in allowed {
            self.target.delete(&p).await?;
            self.ledger.deleted(&p).await.map_err(other)?;
        }
        let blocked = (!blocked.is_empty()).then(|| blocked.join(" ; "));
        if let Some(b) = &blocked {
            tracing::warn!(job = %self.spec.id, reason = %b, "backup: deletions blocked");
        }
        self.update(|s| s.deletes_blocked = blocked);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::MemoryLedger;
    use crate::{FolderTarget, MasterKey, WrappedKey};
    use futures::future::BoxFuture;
    use rustnvr_core::config::{
        BackupContents, BackupJob, BackupMode, BackupRetention, BackupSchedule, BackupTargetConfig,
        Compression,
    };
    use std::sync::Mutex;
    use std::time::Duration;

    struct Fake {
        cameras: Mutex<Vec<CameraSource>>,
        digest: Mutex<[u8; 32]>,
        scratch: PathBuf,
        images: Vec<(String, PathBuf)>,
    }

    impl Sources for Fake {
        fn cameras(&self) -> BoxFuture<'_, Vec<CameraSource>> {
            let c = self.cameras.lock().expect("lock").clone();
            Box::pin(async move { c })
        }
        fn unbackable(&self) -> BoxFuture<'_, Vec<String>> {
            Box::pin(async { vec!["dehors".to_owned()] })
        }
        fn config_digest(&self) -> BoxFuture<'_, Result<[u8; 32], String>> {
            let d = *self.digest.lock().expect("lock");
            Box::pin(async move { Ok(d) })
        }
        fn config_backup(&self) -> BoxFuture<'_, Result<Vec<u8>, String>> {
            let d = *self.digest.lock().expect("lock");
            Box::pin(async move { Ok(d.to_vec()) })
        }
        fn database_snapshot(&self, to: PathBuf) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(
                async move { std::fs::write(to, b"SQLite format 3\0").map_err(|e| e.to_string()) },
            )
        }
        fn image_roots(&self) -> Vec<(String, PathBuf)> {
            self.images.clone()
        }
        fn events_overlap(&self, _: &str, _: i64, _: i64) -> BoxFuture<'_, bool> {
            Box::pin(async { true })
        }
        fn scratch_dir(&self) -> PathBuf {
            self.scratch.clone()
        }
    }

    /// A folder that remembers the order of the writes.
    struct Recording {
        inner: FolderTarget,
        order: Mutex<Vec<String>>,
    }

    impl Target for Recording {
        fn list(
            &self,
            p: &str,
        ) -> BoxFuture<'_, Result<Vec<crate::RemoteEntry>, crate::TargetError>> {
            self.inner.list(p)
        }
        fn put(
            &self,
            path: &str,
            body: crate::Body,
        ) -> BoxFuture<'_, Result<u64, crate::TargetError>> {
            self.order.lock().expect("lock").push(path.to_owned());
            self.inner.put(path, body)
        }
        fn get(&self, p: &str) -> BoxFuture<'_, Result<crate::Body, crate::TargetError>> {
            self.inner.get(p)
        }
        fn delete(&self, p: &str) -> BoxFuture<'_, Result<(), crate::TargetError>> {
            self.inner.delete(p)
        }
        fn free_bytes(&self) -> BoxFuture<'_, Option<u64>> {
            self.inner.free_bytes()
        }
        fn describe(&self) -> String {
            self.inner.describe()
        }
        fn offsite(&self) -> bool {
            false
        }
    }

    struct Setup {
        _dir: tempfile::TempDir,
        rec: PathBuf,
        dest: PathBuf,
        sources: Arc<Fake>,
        ledger: Arc<MemoryLedger>,
        target: Arc<Recording>,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().expect("dir");
        let rec = dir.path().join("rec");
        let dest = dir.path().join("dest");
        let scratch = dir.path().join("tmp");
        std::fs::create_dir_all(&rec).expect("mkdir");
        std::fs::create_dir_all(&scratch).expect("mkdir");
        let sources = Arc::new(Fake {
            cameras: Mutex::new(vec![CameraSource {
                camera: "jardin".to_owned(),
                destination: "local".to_owned(),
                root: rec.clone(),
                problem: None,
            }]),
            digest: Mutex::new([1u8; 32]),
            scratch,
            images: Vec::new(),
        });
        let target = Arc::new(Recording {
            inner: FolderTarget::new(dest.clone(), Arc::new(|| None)),
            order: Mutex::new(Vec::new()),
        });
        Setup {
            _dir: dir,
            rec,
            dest,
            sources,
            ledger: Arc::new(MemoryLedger::default()),
            target,
        }
    }

    fn job(mode: BackupMode, contents: BackupContents, retention: BackupRetention) -> BackupJob {
        BackupJob {
            id: "nas".to_owned(),
            name: "NAS".to_owned(),
            enabled: true,
            target: BackupTargetConfig::Folder {
                destination: "nas".to_owned(),
            },
            contents,
            cameras: None,
            only_events: false,
            mode,
            schedule: (mode == BackupMode::Scheduled).then(|| BackupSchedule {
                // A window that is never now: one hour, on no day of this week… but
                // `days` must not be empty: tomorrow's weekday at an hour ago.
                days: vec![
                    u8::try_from(
                        jiff::ZonedDateTime::now()
                            .tomorrow()
                            .expect("t")
                            .weekday()
                            .to_monday_one_offset(),
                    )
                    .expect("day"),
                ],
                start_hour: 0,
                end_hour: 1,
            }),
            retention,
            max_size_gb: None,
            compression: Compression::Auto,
            encrypt: false,
            max_kbps: None,
            keep_configs: 30,
            config_every_days: None,
            keep_databases: 14,
            database_every_hours: 24,
            alert_after_hours: 24,
            legacy: false,
        }
    }

    const VIDEOS: BackupContents = BackupContents {
        config: false,
        database: false,
        videos: true,
        images: false,
    };

    fn spec(config: BackupJob) -> JobSpec {
        JobSpec {
            id: config.id.clone(),
            origin: "maison".to_owned(),
            config,
            key: None,
            passphrase: None,
        }
    }

    fn segment(rec: &Path, day: &str, name: &str) -> PathBuf {
        let d = rec.join("jardin").join(day);
        std::fs::create_dir_all(&d).expect("mkdir");
        let p = d.join(name);
        std::fs::write(&p, b"fake mp4").expect("write");
        p
    }

    fn start(s: &Setup, config: BackupJob) -> (JobHandle, CancellationToken) {
        let cancel = CancellationToken::new();
        let h = JobHandle::spawn(
            spec(config),
            s.target.clone(),
            s.ledger.clone(),
            s.sources.clone(),
            cancel.clone(),
        )
        .expect("spawn");
        (h, cancel)
    }

    async fn passes(h: &JobHandle, at_least: u64) -> JobStatus {
        let mut rx = h.status();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let s = rx.borrow_and_update().clone();
                if s.passes >= at_least {
                    return s;
                }
                rx.changed().await.expect("status");
            }
        })
        .await
        .expect("pass in time")
    }

    async fn remote(s: &Setup) -> Vec<String> {
        s.target
            .list("")
            .await
            .expect("list")
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    #[tokio::test]
    async fn instant_segment_is_sent() {
        let s = setup();
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        passes(&h, 1).await;
        let seg = segment(&s.rec, "2026-12-31", "20261231T101500.000Z.mp4");
        assert!(h.offer_segment("jardin", seg));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !remote(&s)
                .await
                .contains(&"maison/videos/jardin/2026-12-31/20261231T101500.000Z.mp4".to_owned())
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("sent in time");
        assert!(s.dest.join("maison/rustnvr-backup.json").is_file());
    }

    #[tokio::test]
    async fn catch_up_sends_missing_newest_first() {
        let s = setup();
        segment(&s.rec, "2026-12-29", "20261229T100000.000Z.mp4");
        segment(&s.rec, "2026-12-31", "20261231T100000.000Z.mp4");
        segment(&s.rec, "2026-12-30", "20261230T100000.000Z.mp4");
        segment(&s.rec, "2026-12-30", "20261230T100000.000Z.mp4.part");
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        let st = passes(&h, 1).await;
        assert_eq!(st.last_error, None);
        let got = remote(&s).await;
        let videos: Vec<&String> = got.iter().filter(|p| p.contains("/videos/")).collect();
        assert_eq!(videos.len(), 3, "{got:?}");
        assert_eq!(st.sent_files, 3);
        let order: Vec<String> = s
            .target
            .order
            .lock()
            .expect("lock")
            .iter()
            .filter(|p| p.contains("/videos/"))
            .cloned()
            .collect();
        assert_eq!(
            order,
            vec![
                "maison/videos/jardin/2026-12-31/20261231T100000.000Z.mp4".to_owned(),
                "maison/videos/jardin/2026-12-30/20261230T100000.000Z.mp4".to_owned(),
                "maison/videos/jardin/2026-12-29/20261229T100000.000Z.mp4".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn follow_deletes_only_retention_removed() {
        let s = setup();
        let a = segment(&s.rec, "2026-12-30", "20261230T100000.000Z.mp4");
        let b = segment(&s.rec, "2026-12-30", "20261230T110000.000Z.mp4");
        for n in 0..20 {
            segment(
                &s.rec,
                "2026-12-31",
                &format!("20261231T1000{n:02}.000Z.mp4"),
            );
        }
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        passes(&h, 1).await;
        // The retention deletes a; b disappears without being announced.
        std::fs::remove_file(&a).expect("rm");
        std::fs::remove_file(&b).expect("rm");
        h.retention_deleted("local", vec![a]);
        h.run_now();
        passes(&h, 2).await;
        let got = remote(&s).await;
        assert!(
            !got.iter().any(|p| p.ends_with("20261230T100000.000Z.mp4")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|p| p.ends_with("20261230T110000.000Z.mp4")),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn no_delete_when_source_unhealthy() {
        let s = setup();
        let a = segment(&s.rec, "2026-12-30", "20261230T100000.000Z.mp4");
        for n in 0..20 {
            segment(
                &s.rec,
                "2026-12-31",
                &format!("20261231T1000{n:02}.000Z.mp4"),
            );
        }
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        passes(&h, 1).await;
        s.sources.cameras.lock().expect("lock")[0].problem = Some("partage non monté".to_owned());
        h.retention_deleted("local", vec![a]);
        h.run_now();
        let st = passes(&h, 2).await;
        assert_eq!(st.deletes_blocked, None);
        assert!(
            remote(&s)
                .await
                .iter()
                .any(|p| p.ends_with("20261230T100000.000Z.mp4"))
        );
        assert_eq!(
            s.ledger.pending_deletes(10).await.expect("pending").len(),
            1
        );
    }

    #[tokio::test]
    async fn mass_delete_is_blocked_then_confirmed() {
        let s = setup();
        let mut gone = Vec::new();
        for n in 0..20 {
            let p = segment(
                &s.rec,
                "2026-12-31",
                &format!("20261231T1000{n:02}.000Z.mp4"),
            );
            if n < 5 {
                gone.push(p);
            }
        }
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        passes(&h, 1).await;
        // What was just sent counts as the normal flow: make it old.
        s.ledger.age_all(8 * 86_400_000);
        for p in &gone {
            std::fs::remove_file(p).expect("rm");
        }
        h.retention_deleted("local", gone);
        h.run_now();
        let st = passes(&h, 2).await;
        assert!(st.deletes_blocked.is_some());
        assert_eq!(
            remote(&s)
                .await
                .iter()
                .filter(|p| p.contains("/videos/"))
                .count(),
            20
        );
        h.confirm_deletes();
        let st = passes(&h, 3).await;
        assert_eq!(st.deletes_blocked, None);
        assert_eq!(
            remote(&s)
                .await
                .iter()
                .filter(|p| p.contains("/videos/"))
                .count(),
            15
        );
    }

    #[tokio::test]
    async fn days_retention_on_backup() {
        let s = setup();
        let now = jiff::Timestamp::now();
        let name = |t: jiff::Timestamp| t.strftime("%Y%m%dT%H%M%S.000Z.mp4").to_string();
        let day = |t: jiff::Timestamp| t.strftime("%Y-%m-%d").to_string();
        let old = now - jiff::SignedDuration::from_hours(72);
        let recent = now - jiff::SignedDuration::from_hours(20);
        segment(&s.rec, &day(old), &name(old));
        segment(&s.rec, &day(recent), &name(recent));
        for n in 0..10 {
            let t = now - jiff::SignedDuration::from_mins(n);
            segment(&s.rec, &day(t), &name(t));
        }
        let (h, _c) = start(
            &s,
            job(
                BackupMode::Instant,
                VIDEOS,
                BackupRetention::Days { days: 2 },
            ),
        );
        passes(&h, 1).await;
        h.run_now();
        passes(&h, 2).await;
        let got = remote(&s).await;
        assert!(!got.iter().any(|p| p.ends_with(&name(old))), "{got:?}");
        assert!(got.iter().any(|p| p.ends_with(&name(recent))), "{got:?}");
    }

    #[tokio::test]
    async fn scheduled_waits_for_window() {
        let s = setup();
        let (h, _c) = start(
            &s,
            job(BackupMode::Scheduled, VIDEOS, BackupRetention::Follow),
        );
        let seg = segment(&s.rec, "2026-12-31", "20261231T101500.000Z.mp4");
        h.offer_segment("jardin", seg);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(remote(&s).await.is_empty());
        assert!(h.status().borrow().next_pass_ms.is_some());
        h.run_now();
        passes(&h, 1).await;
        assert_eq!(
            remote(&s)
                .await
                .iter()
                .filter(|p| p.contains("/videos/"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn config_sent_only_when_changed() {
        let s = setup();
        let contents = BackupContents {
            config: true,
            database: false,
            videos: false,
            images: false,
        };
        let mut config = job(BackupMode::Instant, contents, BackupRetention::Follow);
        config.keep_configs = 1;
        let (h, _c) = start(&s, config);
        passes(&h, 1).await;
        h.run_now();
        passes(&h, 2).await;
        let configs = |r: Vec<String>| {
            r.into_iter()
                .filter(|p| p.starts_with("maison/config/"))
                .count()
        };
        assert_eq!(configs(remote(&s).await), 1);
        *s.sources.digest.lock().expect("lock") = [2u8; 32];
        // Names carry the second: wait for the next one.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        h.run_now();
        passes(&h, 3).await;
        // keep_configs = 1: the new one replaced the old one.
        let r = remote(&s).await;
        assert_eq!(configs(r.clone()), 1, "{r:?}");
        let only = r
            .iter()
            .find(|p| p.starts_with("maison/config/"))
            .expect("config");
        assert_eq!(
            std::fs::read(s.dest.join(only)).expect("read"),
            vec![2u8; 32]
        );
    }

    #[tokio::test]
    async fn database_copy_is_sent_and_kept() {
        let s = setup();
        let contents = BackupContents {
            config: false,
            database: true,
            videos: false,
            images: false,
        };
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, contents, BackupRetention::Follow),
        );
        passes(&h, 1).await;
        h.run_now();
        passes(&h, 2).await;
        let dbs: Vec<String> = remote(&s)
            .await
            .into_iter()
            .filter(|p| p.starts_with("maison/db/"))
            .collect();
        assert_eq!(dbs.len(), 1, "every 24 h, not at each pass: {dbs:?}");
        assert!(dbs[0].ends_with(".sqlite.zst"), "{dbs:?}");
        assert_eq!(
            std::fs::read_dir(s.sources.scratch_dir())
                .expect("dir")
                .count(),
            0,
            "temporary copy removed"
        );
    }

    #[tokio::test]
    async fn manifest_rewrapped_on_new_passphrase() {
        let s = setup();
        let key = MasterKey::generate().expect("key");
        let mut sp = spec(job(BackupMode::Instant, VIDEOS, BackupRetention::Follow));
        sp.key = Some(key.clone());
        sp.passphrase = Some("première phrase".to_owned());
        let cancel = CancellationToken::new();
        let h = JobHandle::spawn(
            sp.clone(),
            s.target.clone(),
            s.ledger.clone(),
            s.sources.clone(),
            cancel.clone(),
        )
        .expect("spawn");
        passes(&h, 1).await;
        cancel.cancel();
        sp.passphrase = Some("seconde phrase".to_owned());
        let h = JobHandle::spawn(
            sp,
            s.target.clone(),
            s.ledger.clone(),
            s.sources.clone(),
            CancellationToken::new(),
        )
        .expect("spawn");
        passes(&h, 1).await;
        let text =
            std::fs::read_to_string(s.dest.join("maison/rustnvr-backup.json")).expect("manifest");
        let manifest: serde_json::Value = serde_json::from_str(&text).expect("json");
        let wrapped: WrappedKey = serde_json::from_value(manifest["key"].clone()).expect("key");
        assert_eq!(
            wrapped.unwrap("seconde phrase").expect("unwrap").to_text(),
            key.to_text()
        );
        assert_eq!(manifest["origin"], "maison");
    }

    #[tokio::test]
    async fn encrypted_job_names_and_decodes() {
        let s = setup();
        segment(&s.rec, "2026-12-31", "20261231T101500.000Z.mp4");
        let key = MasterKey::generate().expect("key");
        let mut config = job(BackupMode::Instant, VIDEOS, BackupRetention::Follow);
        config.encrypt = true;
        let mut sp = spec(config);
        sp.key = Some(key.clone());
        sp.passphrase = Some("une phrase".to_owned());
        let h = JobHandle::spawn(
            sp,
            s.target.clone(),
            s.ledger.clone(),
            s.sources.clone(),
            CancellationToken::new(),
        )
        .expect("spawn");
        passes(&h, 1).await;
        let p = s
            .dest
            .join("maison/videos/jardin/2026-12-31/20261231T101500.000Z.mp4.rnvr");
        let mut back = Vec::new();
        crate::decode(
            std::fs::read(&p).expect("read").as_slice(),
            &mut back,
            &crate::Encoding {
                compress: false,
                key: Some(key),
            },
        )
        .expect("decode");
        assert_eq!(back, b"fake mp4");
    }

    #[tokio::test]
    async fn status_reports_unbackable_cameras() {
        let s = setup();
        let (h, _c) = start(
            &s,
            job(BackupMode::Instant, VIDEOS, BackupRetention::Follow),
        );
        let st = passes(&h, 1).await;
        assert_eq!(st.unbackable, vec!["dehors".to_owned()]);
        assert!(st.last_success_ms.is_some());
    }

    #[tokio::test]
    async fn unavailable_target_is_reported_and_retried() {
        let s = setup();
        segment(&s.rec, "2026-12-31", "20261231T101500.000Z.mp4");
        let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = down.clone();
        let target = Arc::new(FolderTarget::new(
            s.dest.clone(),
            Arc::new(move || {
                flag.load(std::sync::atomic::Ordering::SeqCst)
                    .then(|| "partage non monté".to_owned())
            }),
        ));
        let h = JobHandle::spawn(
            spec(job(BackupMode::Instant, VIDEOS, BackupRetention::Follow)),
            target,
            s.ledger.clone(),
            s.sources.clone(),
            CancellationToken::new(),
        )
        .expect("spawn");
        let st = passes(&h, 1).await;
        assert!(
            st.last_error
                .as_deref()
                .is_some_and(|e| e.contains("non monté")),
            "{st:?}"
        );
        assert_eq!(st.last_success_ms, None);
        down.store(false, std::sync::atomic::Ordering::SeqCst);
        h.run_now();
        let st = passes(&h, 2).await;
        assert_eq!(st.last_error, None);
        assert_eq!(st.sent_files, 1);
    }
}

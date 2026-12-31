//! rclone, optional: detected at the start (`rclone version`, program
//! `RUSTNVR_RCLONE` or `rclone`), its services in `rclone.ui.conf` next to
//! the configuration file. The daemon is started at the first use
//! ([`rustnvr_backup::Rclone`]); the API is translated here.

use super::Shared;
use rustnvr_api::{
    ControlError, RcloneAuthorize, RcloneExample, RcloneProvider, RcloneQuestion, RcloneRemote,
    RcloneStep, RcloneTest, RcloneView,
};
use rustnvr_backup::rclone::{QuestionKind, Step};
use rustnvr_backup::{Rclone, TargetError, TargetErrorKind};
use rustnvr_core::config::MANAGED_RCLONE_FILE;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

/// rclone when it works and RustNVR has a configuration file, or why not.
pub(super) async fn detect(
    config_file: Option<&Path>,
    data_dir: PathBuf,
) -> Result<Arc<Rclone>, String> {
    let program = rustnvr_backup::rclone::program();
    if !rustnvr_backup::rclone::works(program.as_os_str()).await {
        info!(rclone = %program.display(), "rclone not found: backups to online services unavailable");
        return Err(
            "rclone n'est pas installé sur le serveur (paquet « rclone », ou RUSTNVR_RCLONE)"
                .to_owned(),
        );
    }
    let Some(config_file) = config_file else {
        return Err(
            "RustNVR n'a pas de fichier de configuration où écrire les services".to_owned(),
        );
    };
    Ok(Rclone::new(
        program,
        config_file.with_file_name(MANAGED_RCLONE_FILE),
        data_dir,
    ))
}

/// The error of the API.
fn control(e: TargetError) -> ControlError {
    match e.kind {
        TargetErrorKind::NotFound => ControlError::NotFound(e.message),
        TargetErrorKind::Unavailable => ControlError::Internal(e.message),
        TargetErrorKind::Other => ControlError::Invalid(e.message),
    }
}

fn rclone(shared: &Shared) -> Result<&Arc<Rclone>, ControlError> {
    shared
        .rclone
        .as_ref()
        .map_err(|why| ControlError::Invalid(why.clone()))
}

fn step(s: Step) -> RcloneStep {
    let done = s.done();
    RcloneStep {
        state: s.state,
        question: s.question.map(|q| RcloneQuestion {
            name: q.name,
            help: q.help,
            kind: match q.kind {
                QuestionKind::Text => "text",
                QuestionKind::Password => "password",
                QuestionKind::Bool => "bool",
                QuestionKind::Choice => "choice",
                QuestionKind::OAuth => "oauth",
            },
            default: q.default,
            examples: q
                .examples
                .into_iter()
                .map(|e| RcloneExample {
                    value: e.value,
                    help: e.help,
                })
                .collect(),
            required: q.required,
            exclusive: q.exclusive,
            advanced: q.advanced,
        }),
        error: s.error,
        done,
    }
}

/// `GET /rclone`.
pub(super) async fn view(shared: &Shared) -> RcloneView {
    let r = match &shared.rclone {
        Ok(r) => r,
        Err(why) => {
            return RcloneView {
                available: false,
                problem: Some(why.clone()),
                remotes: Vec::new(),
            };
        }
    };
    match r.remotes().await {
        Ok(remotes) => RcloneView {
            available: true,
            problem: None,
            remotes: remotes
                .into_iter()
                .map(|r| RcloneRemote {
                    name: r.name,
                    kind: r.kind,
                })
                .collect(),
        },
        Err(e) => RcloneView {
            available: true,
            problem: Some(e.message),
            remotes: Vec::new(),
        },
    }
}

pub(super) async fn providers(shared: &Shared) -> Result<Vec<RcloneProvider>, ControlError> {
    Ok(rclone(shared)?
        .providers()
        .await
        .map_err(control)?
        .into_iter()
        .map(|p| RcloneProvider {
            name: p.name,
            description: p.description,
        })
        .collect())
}

pub(super) async fn create(
    shared: &Shared,
    name: &str,
    kind: &str,
) -> Result<RcloneStep, ControlError> {
    let s = rclone(shared)?.create(name, kind).await.map_err(control)?;
    info!(remote = name, kind, "rclone service being configured");
    Ok(step(s))
}

pub(super) async fn answer(
    shared: &Shared,
    name: &str,
    state: &str,
    result: &str,
) -> Result<RcloneStep, ControlError> {
    let s = rclone(shared)?
        .answer(name, state, result)
        .await
        .map_err(control)?;
    if s.done() {
        info!(remote = name, "rclone service configured");
    }
    Ok(step(s))
}

pub(super) async fn delete(shared: &Shared, name: &str) -> Result<RcloneView, ControlError> {
    let used: Vec<String> = shared
        .backup_jobs
        .settings()
        .jobs
        .iter()
        .filter(|j| {
            matches!(&j.target, rustnvr_core::config::BackupTargetConfig::Rclone { remote, .. } if remote == name)
        })
        .map(|j| j.name.clone())
        .collect();
    if !used.is_empty() {
        return Err(ControlError::Conflict(format!(
            "service utilisé par : {}",
            used.join(", ")
        )));
    }
    let r = rclone(shared)?;
    r.authorize_cancel(name).await;
    r.delete(name).await.map_err(control)?;
    info!(remote = name, "rclone service removed");
    Ok(view(shared).await)
}

pub(super) async fn test(shared: &Shared, name: &str) -> Result<RcloneTest, ControlError> {
    let (kind, free_bytes) = rclone(shared)?.test(name).await.map_err(|e| {
        warn!(remote = name, "rclone service test failed");
        control(e)
    })?;
    Ok(RcloneTest { kind, free_bytes })
}

pub(super) async fn authorize(
    shared: &Shared,
    name: &str,
) -> Result<RcloneAuthorize, ControlError> {
    let url = rclone(shared)?.authorize(name).await.map_err(control)?;
    Ok(RcloneAuthorize { url })
}

pub(super) async fn authorize_finish(
    shared: &Shared,
    name: &str,
    state: &str,
    address: &str,
) -> Result<RcloneStep, ControlError> {
    let s = rclone(shared)?
        .authorize_finish(name, state, address)
        .await
        .map_err(control)?;
    info!(remote = name, "rclone authorization obtained");
    Ok(step(s))
}

pub(super) async fn authorize_cancel(shared: &Shared, name: &str) -> Result<(), ControlError> {
    rclone(shared)?.authorize_cancel(name).await;
    Ok(())
}

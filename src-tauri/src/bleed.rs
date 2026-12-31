mod engine;

use crate::design_scratch::{self, Base, Scratch, Snapshot as ScratchSnapshot};
use engine::{Archive, Fill, Inspection};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{Runtime, State, WebviewWindow, plugin::TauriPlugin};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

const STALE: &str = "Review expired. Preview the current revision again.";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status {},
    Snapshot {},
    Inspect {},
    PrepareEdit { revision: u32, fill: String },
    ApplyEdit { review: u32 },
    Reopen { revision: u32 },
    ReviewImport { revision: u32 },
    ApplyImport { review: u32 },
    Undo { revision: u32 },
    SaveScratch { base: Base, text: String },
    Cancel {},
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
enum Response {
    Status {
        enabled: bool,
    },
    Snapshot {
        design: Option<DesignSnapshot>,
        scratch: ScratchSnapshot,
    },
    Edit {
        review: u32,
        before: Fill,
        after: Fill,
    },
    Import {
        review: u32,
        before: ScratchSnapshot,
        after: String,
    },
    Scratch(ScratchSnapshot),
    Cancelled,
}

#[derive(Serialize)]
struct DesignSnapshot {
    revision: u32,
    fill: Fill,
    inspection: Option<Inspection>,
    can_undo: bool,
}

enum Proposal {
    Edit { before: Fill, after: Fill },
    Import { base: Base, text: String },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Edit,
    Import,
}

impl Proposal {
    fn action(&self) -> Action {
        match self {
            Self::Edit { .. } => Action::Edit,
            Self::Import { .. } => Action::Import,
        }
    }
}

struct Review {
    id: u32,
    revision: u32,
    proposal: Proposal,
}

// Created only from the result of the host-owned native prompt, never IPC.
struct Consent;

impl Consent {
    fn from_native_decision(confirmed: bool) -> Result<Self, String> {
        if confirmed {
            Ok(Self)
        } else {
            Err("Approval declined".into())
        }
    }
}

struct Design {
    archive: Archive,
    previous: Option<Archive>,
    inspection: Option<Inspection>,
    revision: u32,
}

impl Design {
    fn snapshot(&self) -> DesignSnapshot {
        DesignSnapshot {
            revision: self.revision,
            fill: self.archive.fill.clone(),
            inspection: self.inspection.clone(),
            can_undo: self.previous.is_some(),
        }
    }

    fn expect_revision(&self, revision: u32) -> Result<(), String> {
        if revision != self.revision {
            return Err(STALE.into());
        }
        Ok(())
    }

    fn change(&mut self, archive: Archive, _consent: Consent) -> Result<(), String> {
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("Design revision exhausted")?;
        self.previous = Some(std::mem::replace(&mut self.archive, archive));
        self.revision = revision;
        self.inspection = None;
        Ok(())
    }

    fn undo(&mut self, _consent: Consent) -> Result<(), String> {
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("Design revision exhausted")?;
        self.archive = self.previous.take().ok_or("No design edit to undo")?;
        self.revision = revision;
        self.inspection = None;
        Ok(())
    }
}

#[derive(Default)]
struct Session {
    design: Option<Design>,
    pending: Option<Review>,
    review_id: u32,
}

impl Session {
    fn set_review(&mut self, revision: u32, proposal: Proposal) -> Result<u32, String> {
        self.review_id = self
            .review_id
            .checked_add(1)
            .ok_or("Review IDs exhausted")?;
        self.pending = Some(Review {
            id: self.review_id,
            revision,
            proposal,
        });
        Ok(self.review_id)
    }

    fn take_review(&mut self, id: u32, revision: u32, action: Action) -> Result<Proposal, String> {
        match self.pending.as_ref() {
            Some(review)
                if review.id == id
                    && review.revision == revision
                    && review.proposal.action() == action => {}
            _ => return Err(STALE.into()),
        }
        Ok(self.pending.take().ok_or(STALE)?.proposal)
    }
}

pub(crate) struct Bleed {
    image: Option<String>,
    session: AsyncMutex<Session>,
    scratch: Scratch,
    confirmation: AsyncMutex<()>,
    active: Mutex<Option<watch::Sender<bool>>>,
}

impl Bleed {
    pub fn from_env() -> Self {
        let image = configured_image(
            std::env::var("REDNOW_BLEED_SYNTHETIC").ok().as_deref(),
            std::env::var("REDNOW_BLEED_IMAGE_ID").ok(),
        );
        Self {
            image,
            session: AsyncMutex::default(),
            scratch: Scratch::default(),
            confirmation: AsyncMutex::default(),
            active: Mutex::default(),
        }
    }

    pub fn cancel(&self) {
        if let Ok(active) = self.active.lock()
            && let Some(active) = active.as_ref()
        {
            active.send_replace(true);
        }
    }

    fn job(&self) -> Result<Job<'_>, String> {
        let (send, cancelled) = watch::channel(false);
        *self.active.lock().map_err(|_| "Bleed job is unavailable")? = Some(send);
        Ok(Job {
            host: self,
            cancelled,
        })
    }

    fn snapshot(&self, session: &Session) -> Result<Response, String> {
        Ok(Response::Snapshot {
            design: session.design.as_ref().map(Design::snapshot),
            scratch: self.scratch.snapshot()?,
        })
    }

    async fn ask<R: Runtime>(
        &self,
        window: &WebviewWindow<R>,
        message: String,
    ) -> Result<Consent, String> {
        if message.contains(['%', '\0']) {
            return Err("Invalid native approval message".into());
        }
        let _gate = self
            .confirmation
            .try_lock()
            .map_err(|_| "A native approval is already pending")?;
        let (send, receive) = oneshot::channel();
        window
            .dialog()
            .message(message)
            .title("Rednow / Bleed approval")
            .parent(window)
            .buttons(MessageDialogButtons::YesNo)
            .show(move |confirmed| {
                let _ = send.send(confirmed);
            });
        Consent::from_native_decision(receive.await.unwrap_or(false))
    }

    fn apply_import(
        &self,
        base: &Base,
        text: String,
        _consent: Consent,
    ) -> Result<Response, String> {
        Ok(Response::Scratch(
            self.scratch.compare_and_apply(base, text)?,
        ))
    }
}

fn configured_image(flag: Option<&str>, image: Option<String>) -> Option<String> {
    if cfg!(target_os = "linux") && flag == Some("1") {
        image.filter(|value| engine::valid_image(value))
    } else {
        None
    }
}

struct Job<'a> {
    host: &'a Bleed,
    cancelled: watch::Receiver<bool>,
}

impl Job<'_> {
    fn commit<T>(&self, apply: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        // The watch read guard serializes publishing with cancel's send_replace.
        let cancelled = self.cancelled.borrow();
        if *cancelled {
            return Err("Bleed operation cancelled".into());
        }
        apply()
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.host.active.lock() {
            *active = None;
        }
    }
}

fn svg(fill: &Fill) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 128 80\">\n  <rect width=\"128\" height=\"80\" fill=\"{}\"/>\n</svg>\n",
        fill.as_str()
    )
}

#[tauri::command]
async fn request<R: Runtime>(
    window: WebviewWindow<R>,
    host: State<'_, Bleed>,
    request: Request,
) -> Result<Response, String> {
    // The plugin capability excludes remote origins; also bind to the app window.
    if window.label() != "main" {
        return Err("Bleed is only available from the main Rednow window".into());
    }
    if matches!(request, Request::Status {}) {
        return Ok(Response::Status {
            enabled: host.image.is_some(),
        });
    }
    let image = host
        .image
        .as_deref()
        .ok_or("The synthetic Bleed slice is disabled")?;
    match request {
        Request::Cancel {} => {
            host.cancel();
            return Ok(Response::Cancelled);
        }
        Request::SaveScratch { base, text } => {
            if text.len() > design_scratch::LIMIT {
                return Err("Scratch text exceeds 8 KiB".into());
            }
            if host.scratch.snapshot()?.base != base {
                return Err("Scratch changed. Refresh before saving.".into());
            }
            let consent = host
                .ask(
                    &window,
                    format!(
                        "Save manual changes to synthetic scratch {}?\n\n{} bytes\nSHA-256: {}",
                        design_scratch::NAME,
                        text.len(),
                        design_scratch::hash(text.as_bytes())
                    ),
                )
                .await?;
            return host.apply_import(&base, text, consent);
        }
        _ => {}
    }
    let mut session = host
        .session
        .try_lock()
        .map_err(|_| "A Bleed operation is already running")?;
    match request {
        Request::Snapshot {} => return host.snapshot(&session),
        Request::Inspect {} => {
            if session.design.is_none() {
                let job = host.job()?;
                let archive = engine::create(image, &job.cancelled).await?;
                let inspection = engine::inspect(image, &archive, &job.cancelled).await?;
                job.commit(|| {
                    session.design = Some(Design {
                        archive,
                        previous: None,
                        inspection: Some(inspection),
                        revision: 1,
                    });
                    Ok(())
                })?;
            }
            return host.snapshot(&session);
        }
        _ => {}
    }
    let revision_now = session
        .design
        .as_ref()
        .ok_or("Inspect the synthetic card first")?
        .revision;
    match request {
        Request::PrepareEdit { revision, fill } => {
            let design = session.design.as_ref().ok_or(STALE)?;
            design.expect_revision(revision)?;
            if design.inspection.is_none() {
                return Err("Reopen the design before editing".into());
            }
            let before = design.archive.fill.clone();
            let after = Fill::parse(&fill)?;
            if before == after {
                return Err("Choose a different fill".into());
            }
            let review = session.set_review(
                revision,
                Proposal::Edit {
                    before: before.clone(),
                    after: after.clone(),
                },
            )?;
            Ok(Response::Edit {
                review,
                before,
                after,
            })
        }
        Request::ApplyEdit { review } => {
            let Proposal::Edit { before, after } =
                session.take_review(review, revision_now, Action::Edit)?
            else {
                return Err(STALE.into());
            };
            let consent = host.ask(&window, format!(
                        "Change the fill of the Synthetic card in Rednow's temporary Bleed document?\n\nRevision {revision_now}\n{} to {}",
                before.as_str(), after.as_str()
            )).await?;
            let design = session.design.as_mut().ok_or(STALE)?;
            let job = host.job()?;
            let staged = engine::edit(image, &design.archive, after, &job.cancelled).await?;
            job.commit(|| design.change(staged, consent))?;
            host.snapshot(&session)
        }
        Request::Reopen { revision } => {
            let design = session.design.as_mut().ok_or(STALE)?;
            design.expect_revision(revision)?;
            let job = host.job()?;
            let inspection = engine::inspect(image, &design.archive, &job.cancelled).await?;
            job.commit(|| {
                design.inspection = Some(inspection);
                Ok(())
            })?;
            host.snapshot(&session)
        }
        Request::ReviewImport { revision } => {
            let design = session.design.as_ref().ok_or(STALE)?;
            design.expect_revision(revision)?;
            if design.inspection.is_none() {
                return Err("Reopen the edit before reviewing import".into());
            }
            let before = host.scratch.snapshot()?;
            let after = svg(&design.archive.fill);
            let review = session.set_review(
                revision,
                Proposal::Import {
                    base: before.base.clone(),
                    text: after.clone(),
                },
            )?;
            Ok(Response::Import {
                review,
                before,
                after,
            })
        }
        Request::ApplyImport { review } => {
            let Proposal::Import { base, text } =
                session.take_review(review, revision_now, Action::Import)?
            else {
                return Err(STALE.into());
            };
            let consent = host.ask(&window, format!(
                "Replace synthetic IDE scratch {} with this reviewed SVG?\n\nScratch revision {}\nBase SHA-256: {}\n\n{}",
                design_scratch::NAME, base.revision, base.hash, text
            )).await?;
            host.apply_import(&base, text, consent)
        }
        Request::Undo { revision } => {
            let design = session.design.as_mut().ok_or(STALE)?;
            design.expect_revision(revision)?;
            let previous = design.previous.as_ref().ok_or("No design edit to undo")?;
            let consent = host.ask(&window, format!(
                        "Undo the last fill edit in the synthetic Bleed document?\n\n{} to {}\n\nThe IDE scratch will not change.",
                design.archive.fill.as_str(), previous.fill.as_str()
            )).await?;
            design.undo(consent)?;
            session.pending = None;
            host.snapshot(&session)
        }
        _ => Err("Unexpected Bleed operation".into()),
    }
}

pub(crate) fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri::plugin::Builder::new("bleed")
        .invoke_handler(tauri::generate_handler![request])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flag_defaults_off_and_ipc_has_no_approval_or_raw_engine_arguments() {
        let image = format!("sha256:{}", "a".repeat(64));
        assert!(configured_image(None, Some(image.clone())).is_none());
        assert!(configured_image(Some("true"), Some(image)).is_none());
        assert!(configured_image(Some("1"), Some("bleed:latest".into())).is_none());
        for msg in [
            json!({"op": "mcp", "method": "tool"}),
            json!({"op": "inspect", "path": "/real-project"}),
            json!({"op": "apply_edit", "review": 1, "approved": true}),
            json!({"op": "apply_import", "review": 1, "text": "<svg/>"}),
        ] {
            assert!(serde_json::from_value::<Request>(msg).is_err());
        }
    }

    #[test]
    fn reviews_are_single_use_bound_to_action_and_design_version() {
        let mut session = Session::default();
        let review = session
            .set_review(
                5,
                Proposal::Edit {
                    before: Fill::parse("#126C7A").unwrap(),
                    after: Fill::parse("#E78536").unwrap(),
                },
            )
            .unwrap();
        assert!(session.take_review(review, 5, Action::Import).is_err());
        assert!(session.take_review(review, 6, Action::Edit).is_err());
        assert!(session.take_review(review, 5, Action::Edit).is_ok());
        assert!(Consent::from_native_decision(false).is_err());
        assert!(session.take_review(review, 5, Action::Edit).is_err());
    }

    #[test]
    fn cancellation_before_publication_never_commits_and_does_not_poison_next_job() {
        let host = Bleed::from_env();
        let mut committed = false;
        let job = host.job().unwrap();
        host.cancel();
        assert!(
            job.commit(|| {
                committed = true;
                Ok(())
            })
            .is_err()
        );
        assert!(!committed);
        drop(job);
        host.job()
            .unwrap()
            .commit(|| {
                committed = true;
                Ok(())
            })
            .unwrap();
        assert!(committed);
    }

    #[test]
    fn edit_output_cannot_overwrite_scratch_changed_between_review_and_consent() {
        let host = Bleed::from_env();
        let reviewed_base = host.scratch.snapshot().unwrap().base;
        let replacement = svg(&Fill::parse("#E78536").unwrap());
        host.scratch
            .compare_and_apply(&reviewed_base, "user edit".into())
            .unwrap();
        let consent = Consent::from_native_decision(true).unwrap();
        assert!(
            host.apply_import(&reviewed_base, replacement, consent)
                .is_err()
        );
        assert_eq!(host.scratch.snapshot().unwrap().text, "user edit");
    }
}

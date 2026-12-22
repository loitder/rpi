//! Independent session forking with ancestor-chain extraction and artifact hard-linking/copying.

use super::{ForkOptions, SessionStore};
use crate::{
    CreateSessionOptions, LiveSessionOverlay, LogEvent, SessionLog, StoreError,
    storage::ARTIFACTS_DIR,
};
use rpi_protocol::{Session, SessionId, SessionOrigin};
use std::path::PathBuf;

impl SessionStore {
    /// Lock-free reads a consistent prefix snapshot of `source_id` up to `options.from_item_id`
    /// (or active `head` when `None`) and materializes an independent child session.
    ///
    /// Copies (preferring hard-links, falling back to atomic copies across filesystems) all
    /// artifacts referenced by the forked ancestor chain, latest environment snapshot, and active
    /// prune targets so deleting the source session never breaks the fork.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnknownItem`], [`StoreError::Invalid`], or
    /// [`StoreError::Io`].
    pub fn fork(&self, source_id: &SessionId, options: ForkOptions) -> Result<Session, StoreError> {
        let source = self.read_state(source_id)?;
        let snapshot = source.resolve_fork_snapshot(options.from_item_id.as_ref())?;

        let create_opts = CreateSessionOptions {
            session_id: None,
            cwd: PathBuf::from(source.cwd()),
            workspace: Some(source.workspace().clone()),
            model: source.model().clone(),
            origin: SessionOrigin::Fork {
                source_session_id: source_id.clone(),
                source_item_id: snapshot.source_node_id.clone(),
            },
            title: options.title.or_else(|| source.title().map(str::to_owned)),
            metadata: options
                .metadata
                .unwrap_or_else(|| source.metadata().clone()),
            memory_artifact_limit_bytes: None,
        };

        let mut child_log = SessionLog::create_persisted(&self.root, create_opts)?;
        let child_artifacts_dir = child_log
            .session_dir()
            .expect("persisted child log has a session directory")
            .join(ARTIFACTS_DIR);

        // Hard-link (or copy) referenced artifacts BEFORE writing log references.
        let source_artifacts = self.artifacts(source_id);
        for art_id in &snapshot.referenced_artifacts {
            source_artifacts.link_or_copy_to(art_id, &child_artifacts_dir)?;
        }

        let trailing_latest_env = if snapshot.latest_env != snapshot.baseline_env {
            snapshot.latest_env
        } else {
            None
        };
        let mut events = Vec::with_capacity(
            usize::from(snapshot.baseline_env.is_some())
                + snapshot.nodes.len()
                + usize::from(trailing_latest_env.is_some())
                + snapshot.prunes.len(),
        );
        if let Some(env) = snapshot.baseline_env {
            events.push(LogEvent::EnvironmentSnapshot(env));
        }
        for node in snapshot.nodes {
            events.push(LogEvent::HistoryNode { node });
        }
        if let Some(env) = trailing_latest_env {
            events.push(LogEvent::EnvironmentSnapshot(env));
        }
        for prune in snapshot.prunes {
            events.push(LogEvent::ContextPruned(prune));
        }

        if !events.is_empty() {
            child_log.commit_batch(events)?;
        }

        let child_snapshot = child_log
            .state()
            .session_snapshot(LiveSessionOverlay::persisted(
                child_log.state().inferred_persisted_status(),
            ));
        child_log.close()?;
        Ok(child_snapshot)
    }
}

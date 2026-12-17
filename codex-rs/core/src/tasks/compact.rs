use std::sync::Arc;

use super::SessionTask;
use super::SessionTaskResult;
use super::emit_compact_metric;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::state::TaskKind;
use codex_config::config_toml::ModelOffloadCompactionLocalHandoffRole;
use codex_features::Feature;
use codex_model_provider::RemoteCompactionSupport;
use codex_protocol::protocol::EventMsg;
use codex_user_input::ResolvedUserInput;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default)]
pub(crate) struct CompactTask;

impl SessionTask for CompactTask {
    fn kind(&self) -> TaskKind {
        TaskKind::Compact
    }

    fn span_name(&self) -> &'static str {
        "session_task.compact"
    }

    async fn run(
        self: Arc<Self>,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        _input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> SessionTaskResult {
        let _profile_guard = ctx.turn_timing_state.begin_compaction();
        let _compaction_span = tracing::trace_span!(
            "codex.compaction",
            codex.turn.phase = "compaction",
            conversation.id = %session.thread_id,
            turn.id = %ctx.sub_id,
        );
        // Preparation errors must reach the task runner, which reports them to the client.
        session.emit_turn_started(&ctx, TaskKind::Compact).await;
        session.check_rollout_budget()?;
        let step_context = session
            .capture_step_context(Arc::clone(&ctx), &cancellation_token)
            .await?;
        let world_state = Arc::new(
            session
                .build_world_state_for_step(&step_context, /*new_window*/ true)
                .await?,
        );
        if ctx.config.features.enabled(Feature::TokenBudget) {
            // Preparing the context may wait; this reset never sends a model request.
            session.check_rollout_budget()?;
            crate::compact_token_budget::run_manual_compact_task(
                session,
                step_context,
                world_state,
            )
            .await?;
            return Ok(None);
        }

        let mut client_session = session.services.model_client.new_session();
        let full_local = client_session.full_local_offload_enabled();
        let mut use_remote = !full_local
            && crate::compact::should_use_remote_compact_task_with_offload_policy(
                ctx.provider.as_ref(),
                session.services.model_client.offload_ever_used(),
                client_session.local_offload_enabled_for_turns(),
                client_session.effective_model_offload_compaction_policy(),
            );
        let uses_local_offload = !use_remote
            && client_session.effective_model_offload_compaction_policy()
                == codex_config::config_toml::ModelOffloadCompactionPolicy::Local;
        if uses_local_offload {
            if let Err(err) = client_session
                .require_local_offload_context(&ctx.config.model_offload.context)
                .await
            {
                session.track_turn_codex_error(ctx.as_ref(), &err);
                session
                    .send_event(
                        &ctx,
                        EventMsg::Error(err.to_error_event(/*message_prefix*/ None)),
                    )
                    .await;
                return Ok(None);
            }
            let recovery = crate::session::turn::maybe_recover_remote_compaction_for_local_route(
                &session,
                &ctx,
                &mut client_session,
            )
            .await;
            if full_local {
                recovery?;
                crate::session::turn::ensure_no_remote_compaction_for_local_sampling(
                    &session,
                    &client_session,
                )
                .await?;
            } else if let Err(err) = recovery {
                tracing::warn!(
                    error = %err,
                    "manual local compaction recovery failed; falling back to primary compaction"
                );
                use_remote = true;
            } else if crate::compaction_recovery::active_history_has_remote_compaction(
                &session
                    .clone_history()
                    .await
                    .raw_items()
                    .cloned()
                    .collect::<Vec<_>>(),
            ) {
                use_remote = true;
            }
        }
        let remote_compaction = if use_remote {
            ctx.provider.capabilities().remote_compaction
        } else {
            RemoteCompactionSupport::Unsupported
        };
        let result = match remote_compaction {
            RemoteCompactionSupport::V2 => {
                emit_compact_metric(
                    &session.services.session_telemetry,
                    "remote_v2",
                    /*manual*/ true,
                );
                crate::compact_remote_v2::run_remote_compact_task(
                    session.clone(),
                    step_context,
                    world_state,
                )
                .await
            }
            RemoteCompactionSupport::Unsupported => {
                emit_compact_metric(
                    &session.services.session_telemetry,
                    "local",
                    /*manual*/ true,
                );
                let local_handoff_role = if !use_remote && uses_local_offload {
                    ctx.config.model_offload.compaction_local_handoff_role
                } else {
                    ModelOffloadCompactionLocalHandoffRole::UserSummary
                };
                let input = vec![ResolvedUserInput::text(
                    crate::compact::local_compaction_prompt(&ctx, local_handoff_role).to_string(),
                )];
                crate::compact::run_compact_task(
                    Arc::clone(&session),
                    step_context,
                    client_session,
                    world_state,
                    input,
                )
                .await
            }
        };
        if let Err(err) = result {
            if super::ends_turn_as_interrupted(&err) {
                return Err(err);
            }
            let error = err.to_codex_protocol_error();
            if error.is_usage_limit() {
                // Compaction already emitted the error; notify extensions without emitting it twice.
                session
                    .emit_turn_error_lifecycle(ctx.as_ref(), error, err.details())
                    .await;
            }
        }
        Ok(None)
    }
}

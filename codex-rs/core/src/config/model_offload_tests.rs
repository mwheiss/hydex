use super::*;
use codex_config::config_toml::ModelOffloadCompactionLocalHandoffRole;
use codex_config::config_toml::ModelOffloadCompactionPolicy;
use codex_config::config_toml::ModelOffloadCompactionRecoveryProjection;
use codex_config::config_toml::ModelOffloadMemoryMode;
use codex_config::config_toml::ModelOffloadMode;
use codex_protocol::config_types::ModelOffloadRuntimeOverride;
use core_test_support::TempDirExt;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

#[tokio::test]
async fn load_config_defaults_model_offload_disabled() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let config = Config::load_from_base_config_with_overrides(
        ConfigToml::default(),
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await?;

    assert!(!config.model_offload.enabled);
    assert!(config.model_offload.provider_id.is_none());
    assert!(config.model_offload.provider.is_none());
    assert!(config.model_offload.model.is_none());
    assert_eq!(
        config.model_offload.compaction_policy,
        ModelOffloadCompactionPolicy::Local
    );
    assert_eq!(
        config.model_offload.memory_mode,
        ModelOffloadMemoryMode::Primary
    );
    assert_eq!(
        config.model_offload.compaction_local_handoff_role,
        ModelOffloadCompactionLocalHandoffRole::AssistantState
    );
    assert_eq!(
        config.model_offload.compaction_recovery.model,
        crate::config::ModelOffloadCompactionRecoveryModel::Explicit("gpt-6-luna".to_string())
    );
    assert_eq!(
        config.model_offload.compaction_recovery.reasoning_effort,
        ReasoningEffort::None
    );
    assert_eq!(
        config.model_offload.compaction_recovery.projection,
        ModelOffloadCompactionRecoveryProjection::AssistantState
    );
    assert_eq!(
        config.model_offload.validation,
        crate::config::ModelOffloadValidationConfig::default()
    );
    assert!(config.model_offload.runtime_override.is_none());
    assert!(!config.model_offload.effective_enabled());

    Ok(())
}

#[tokio::test]
async fn load_config_resolves_model_offload_provider() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload]
enabled = true
provider = "local"
model = "local-responses-model"

[model_offload.compaction]
policy = "primary"
local_handoff_role = "assistant_state"

[model_offload.compaction.recovery]
model = "gpt-5.4"
reasoning_effort = "low"
projection = "user_handoff"

[model_offload.context]
context_window = 200000
auto_compact_token_limit = 250000

[model_offload.validation]
enabled = false
validator_attempts = 5
generation_retries = 2
retry_temperature = 0.02
memory_temperature = 0.03
compaction_temperature = 0.04
validator_temperature = 0.05
final_text = false
tool_calls = true
structured_outputs = false
memory = false
compaction = true

[model_providers.local]
name = "Local Responses"
base_url = "http://127.0.0.1:11434/v1"
wire_api = "responses"
"#,
    )
    .expect("model offload TOML should deserialize");

    let config = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await?;

    assert!(config.model_offload.enabled);
    assert_eq!(config.model_offload.provider_id.as_deref(), Some("local"));
    assert_eq!(
        config.model_offload.model.as_deref(),
        Some("local-responses-model")
    );
    assert_eq!(
        config
            .model_offload
            .provider
            .as_ref()
            .map(|provider| provider.name.as_str()),
        Some("Local Responses")
    );
    assert_eq!(
        config.model_offload.compaction_policy,
        ModelOffloadCompactionPolicy::Primary
    );
    assert_eq!(
        config.model_offload.memory_mode,
        ModelOffloadMemoryMode::Local
    );
    assert_eq!(
        config.model_offload.compaction_local_handoff_role,
        ModelOffloadCompactionLocalHandoffRole::AssistantState
    );
    assert_eq!(
        config.model_offload.compaction_recovery.model,
        crate::config::ModelOffloadCompactionRecoveryModel::Explicit("gpt-5.4".to_string())
    );
    assert_eq!(
        config.model_offload.compaction_recovery.reasoning_effort,
        ReasoningEffort::Low
    );
    assert_eq!(
        config.model_offload.compaction_recovery.projection,
        ModelOffloadCompactionRecoveryProjection::UserHandoff
    );
    assert!(config.model_offload.effective_enabled());
    assert_eq!(config.model_offload.context.context_window, Some(200_000));
    assert_eq!(
        config
            .model_offload
            .context
            .effective_context_window_percent,
        95
    );
    assert_eq!(
        config.model_offload.context.effective_context_window(),
        Some(190_000)
    );
    assert_eq!(
        config.model_offload.context.auto_compact_token_limit(),
        Some(180_000)
    );
    assert_eq!(
        config.model_offload.validation,
        crate::config::ModelOffloadValidationConfig {
            enabled: false,
            validator_attempts: 5,
            generation_retries: 2,
            retry_temperature: 0.02,
            memory_temperature: Some(0.03),
            compaction_temperature: Some(0.04),
            validator_temperature: Some(0.05),
            final_text: false,
            tool_calls: true,
            structured_outputs: false,
            memory: false,
            compaction: true,
        }
    );

    Ok(())
}

#[tokio::test]
async fn load_config_parses_model_offload_memory_modes() -> std::io::Result<()> {
    for (memory_mode, expected) in [
        ("off", ModelOffloadMemoryMode::Off),
        ("primary", ModelOffloadMemoryMode::Primary),
        ("local", ModelOffloadMemoryMode::Local),
    ] {
        let codex_home = TempDir::new()?;
        let cfg: ConfigToml = toml::from_str(&format!(
            r#"
[model_offload]
memory_mode = "{memory_mode}"
provider = "local"

[model_providers.local]
name = "Local Responses"
base_url = "http://127.0.0.1:11434/v1"
wire_api = "responses"
"#
        ))
        .expect("model offload TOML should deserialize");

        let config = Config::load_from_base_config_with_overrides(
            cfg,
            ConfigOverrides::default(),
            codex_home.abs(),
        )
        .await?;

        assert_eq!(config.model_offload.memory_mode, expected);
    }

    Ok(())
}

#[tokio::test]
async fn load_config_rejects_local_memory_mode_without_provider() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload]
memory_mode = "local"
"#,
    )
    .expect("model offload TOML should deserialize");

    let err = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await
    .expect_err("local memory mode should require a provider");

    assert_eq!(
        err.kind(),
        std::io::ErrorKind::InvalidInput,
        "unexpected error: {err}"
    );

    Ok(())
}

#[tokio::test]
async fn load_config_parses_user_summary_model_offload_local_handoff_role() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload.compaction]
local_handoff_role = "user_summary"
"#,
    )
    .expect("model offload TOML should deserialize");

    let config = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await?;

    assert_eq!(
        config.model_offload.compaction_local_handoff_role,
        ModelOffloadCompactionLocalHandoffRole::UserSummary
    );

    Ok(())
}

#[tokio::test]
async fn load_config_parses_primary_model_offload_recovery_model() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload.compaction.recovery]
model = "primary"
"#,
    )
    .expect("model offload TOML should deserialize");

    let config = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await?;

    assert_eq!(
        config.model_offload.compaction_recovery.model,
        crate::config::ModelOffloadCompactionRecoveryModel::Primary
    );
    assert_eq!(
        config.model_offload.compaction_recovery.reasoning_effort,
        ReasoningEffort::None
    );
    assert_eq!(
        config.model_offload.compaction_recovery.projection,
        ModelOffloadCompactionRecoveryProjection::AssistantState
    );

    Ok(())
}

#[tokio::test]
async fn load_config_rejects_empty_model_offload_recovery_model() {
    let codex_home = TempDir::new().expect("create tempdir");
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload.compaction.recovery]
model = ""
"#,
    )
    .expect("model offload TOML should deserialize");

    let err = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await
    .expect_err("empty recovery model should be rejected");

    assert!(
        err.to_string()
            .contains("model_offload.compaction.recovery.model must not be empty"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn load_config_rejects_openai_model_offload_provider() {
    let codex_home = TempDir::new().expect("create tempdir");
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload]
enabled = true
provider = "openai"
"#,
    )
    .expect("model offload TOML should deserialize");

    let err = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides::default(),
        codex_home.abs(),
    )
    .await
    .expect_err("OpenAI provider must not be accepted for local offload");

    assert!(
        err.to_string()
            .contains("model_offload.provider must identify a non-OpenAI local provider")
    );
}

#[tokio::test]
async fn load_config_runtime_force_off_disables_effective_model_offload() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload]
enabled = true
provider = "local"

[model_providers.local]
name = "Local Responses"
base_url = "http://127.0.0.1:11434/v1"
wire_api = "responses"
"#,
    )
    .expect("model offload TOML should deserialize");

    let config = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides {
            model_offload_override: Some(ModelOffloadRuntimeOverride::ForceOff),
            ..Default::default()
        },
        codex_home.abs(),
    )
    .await?;

    assert!(config.model_offload.enabled);
    assert!(!config.model_offload.effective_enabled());
    assert!(config.model_offload.provider.is_some());

    Ok(())
}

#[tokio::test]
async fn load_config_runtime_force_on_enables_config_disabled_model_offload() -> std::io::Result<()>
{
    let codex_home = TempDir::new()?;
    let cfg: ConfigToml = toml::from_str(
        r#"
[model_offload]
enabled = false
provider = "local"
model = "local-responses-model"

[model_providers.local]
name = "Local Responses"
base_url = "http://127.0.0.1:11434/v1"
wire_api = "responses"
"#,
    )
    .expect("model offload TOML should deserialize");

    let config = Config::load_from_base_config_with_overrides(
        cfg,
        ConfigOverrides {
            model_offload_override: Some(ModelOffloadRuntimeOverride::ForceOn),
            ..Default::default()
        },
        codex_home.abs(),
    )
    .await?;

    assert!(!config.model_offload.enabled);
    assert_eq!(
        config.model_offload.runtime_override,
        Some(ModelOffloadRuntimeOverride::ForceOn)
    );
    assert!(config.model_offload.effective_enabled());
    assert!(config.model_offload.provider.is_some());

    Ok(())
}

#[test]
fn config_toml_rejects_non_responses_model_offload_provider() {
    let err = toml::from_str::<ConfigToml>(
        r#"
[model_offload]
enabled = true
provider = "local"

[model_providers.local]
name = "Local Chat"
base_url = "http://127.0.0.1:11434/v1"
wire_api = "chat"
"#,
    )
    .expect_err("non-responses provider wire api must be rejected");

    assert!(err.to_string().contains("wire_api = \"chat\""));
}

#[test]
fn full_local_config_preserves_explicit_memory_off_and_override_precedence() {
    let mut config = super::ModelOffloadConfig {
        enabled: true,
        mode: ModelOffloadMode::Full,
        memory_mode: ModelOffloadMemoryMode::Primary,
        ..Default::default()
    };
    assert!(config.full_local_enabled());
    assert_eq!(
        config.effective_memory_mode(),
        ModelOffloadMemoryMode::Local
    );
    config.memory_mode = ModelOffloadMemoryMode::Off;
    assert_eq!(config.effective_memory_mode(), ModelOffloadMemoryMode::Off);
    for runtime in [
        ModelOffloadRuntimeOverride::ForceOn,
        ModelOffloadRuntimeOverride::ForceOff,
    ] {
        config.runtime_override = Some(runtime);
        assert!(!config.full_local_enabled());
    }
    config.enabled = false;
    config.runtime_override = Some(ModelOffloadRuntimeOverride::ForceFull);
    assert!(config.full_local_enabled());
}

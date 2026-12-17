use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_app_server_protocol::HydexOffloadModel;
use codex_app_server_protocol::HydexOffloadModelsResponse;
use codex_model_provider_info::ModelProviderInfo;
use tempfile::NamedTempFile;

const PREFERENCE_FILE: &str = "hydex-offload-model";
const SWISSAI_KEY_FILE: &str = "swissai-api-key";
const SWISSAI_BASE_URL: &str = "https://api.swissai.svc.cscs.ch/v1";
const CONFIGURED_MODEL: &str = "configured";

#[derive(Debug)]
pub(crate) struct SwissAiModel {
    id: &'static str,
    label: &'static str,
    deployment: &'static str,
    backend: &'static str,
    pub(crate) context_window: i64,
}

// These are explicit Responses-capable deployments on the SwissAI gateway.
// CSCS publishes the runtime limits for L1. Use a conservative fallback on Slurm.
const SWISSAI_MODELS: &[SwissAiModel] = &[
    SwissAiModel {
        id: "kimi-k3.1-pro",
        label: "Kimi K3.1 Pro",
        deployment: "CSCS-Inference/moonshotai/Kimi-K3.1-Pro",
        backend: "SwissAI · CSCS L1",
        context_window: 1_048_576,
    },
    SwissAiModel {
        id: "glm-5.3",
        label: "GLM-5.3",
        deployment: "CSCS-Inference/zai-org/GLM-5.3",
        backend: "SwissAI · CSCS L1",
        context_window: 1_048_576,
    },
    SwissAiModel {
        id: "deepseek-v4.1-flash",
        label: "DeepSeek V4.1 Flash (1214)",
        deployment: "CSCS-Inference/deepseek-ai/DeepSeek-V4.1-Flash-1214",
        backend: "SwissAI · CSCS L1",
        context_window: 1_048_576,
    },
    SwissAiModel {
        id: "qwen3.8-27b",
        label: "Qwen3.8 27B",
        deployment: "SwissAI-Research/Qwen/Qwen3.8-27B",
        backend: "SwissAI · Slurm",
        context_window: 131_072,
    },
    SwissAiModel {
        id: "qwen3.8-flash-next",
        label: "Qwen3.8 Flash Next FP8",
        deployment: "CSCS-Inference/Qwen/Qwen3.8-Flash-Next-FP8",
        backend: "SwissAI · CSCS L1",
        context_window: 262_144,
    },
];

impl SwissAiModel {
    pub(crate) fn provider(&self) -> ModelProviderInfo {
        ModelProviderInfo {
            name: self.backend.to_owned(),
            base_url: Some(SWISSAI_BASE_URL.to_owned()),
            // SwissAI proxies upstream streaming requests with a five-minute idle limit.
            stream_idle_timeout_ms: Some(300_000),
            ..Default::default()
        }
    }

    pub(crate) fn deployment(&self) -> &'static str {
        self.deployment
    }
}

pub(crate) fn selected_swissai_model(
    codex_home: &Path,
) -> io::Result<Option<&'static SwissAiModel>> {
    match fs::read_to_string(codex_home.join(PREFERENCE_FILE)) {
        Ok(value) => model_for_id(value.trim()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn model_for_id(id: &str) -> io::Result<Option<&'static SwissAiModel>> {
    if id == CONFIGURED_MODEL {
        return Ok(None);
    }
    SWISSAI_MODELS
        .iter()
        .find(|model| model.id == id)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unknown Hydex offload model."))
}

pub fn list_offload_models(codex_home: &Path) -> io::Result<HydexOffloadModelsResponse> {
    let selected = selected_swissai_model(codex_home)?.map_or(CONFIGURED_MODEL, |model| model.id);
    let configured = HydexOffloadModel {
        id: CONFIGURED_MODEL.to_owned(),
        label: "Configured provider".to_owned(),
        backend: None,
        model: None,
    };
    let models = std::iter::once(configured)
        .chain(SWISSAI_MODELS.iter().map(|model| HydexOffloadModel {
            id: model.id.to_owned(),
            label: model.label.to_owned(),
            backend: Some(model.backend.to_owned()),
            model: Some(model.deployment.to_owned()),
        }))
        .collect();
    Ok(HydexOffloadModelsResponse {
        selected: selected.to_owned(),
        models,
    })
}

pub fn select_offload_model(codex_home: &Path, id: &str) -> io::Result<()> {
    if model_for_id(id)?.is_some() {
        read_swissai_key(codex_home)?;
    }
    fs::create_dir_all(codex_home)?;
    let mut file = NamedTempFile::new_in(codex_home)?;
    writeln!(file, "{id}")?;
    file.persist(codex_home.join(PREFERENCE_FILE))?;
    Ok(())
}

pub fn ensure_swissai_key_file(codex_home: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(codex_home)?;
    let path = codex_home.join(SWISSAI_KEY_FILE);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(_) => Ok(path),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(path),
        Err(err) => Err(err),
    }
}

pub(crate) fn read_swissai_key(codex_home: &Path) -> io::Result<String> {
    let path = codex_home.join(SWISSAI_KEY_FILE);
    let invalid_key = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Paste your SwissAI API key on one line in {}.",
                path.display()
            ),
        )
    };
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(invalid_key()),
        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!("Could not read the SwissAI key from {}.", path.display()),
            ));
        }
    };
    let key = content.trim();
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(invalid_key());
    }
    Ok(key.to_owned())
}

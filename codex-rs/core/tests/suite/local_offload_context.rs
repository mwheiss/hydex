use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use anyhow::Result;
use codex_config::config_toml::ModelOffloadMemoryMode;
use codex_core::TurnInputRequest;
use codex_core::config::Config;
use codex_core::config::ModelOffloadConfig;
use codex_core::config::ModelOffloadContextConfig;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::ToolContributor;
use codex_history::InitialHistory;
use codex_history::RolloutItem;
use codex_model_provider_info::WireApi;
use codex_model_provider_info::create_oss_provider_with_base_url;
use codex_protocol::openai_models::ToolMode;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InternalSessionSource;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::SessionSource;
use codex_protocol::user_input::UserInput;
use codex_tools::JsonToolOutput;
use codex_tools::ToolCall;
use codex_tools::ToolExecutor;
use codex_tools::ToolExecutorFuture;
use codex_tools::ToolName;
use codex_tools::ToolOutput;
use codex_tools::ToolSpec;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

const LOCAL_MODEL: &str = "local-responses-model";

fn model_offload_config(local_server: &MockServer, enabled: bool) -> ModelOffloadConfig {
    let mut provider = create_oss_provider_with_base_url(
        &format!("{}/v1", local_server.uri()),
        WireApi::Responses,
    );
    provider.name = "local-test-provider".to_string();
    provider.http_headers = Some(HashMap::from([(
        "x-local-test-token".to_string(),
        "local-only".into(),
    )]));
    provider.request_max_retries = Some(0);
    provider.stream_max_retries = Some(0);
    provider.supports_websockets = false;

    let mut config = ModelOffloadConfig {
        enabled,
        provider_id: Some(provider.name.clone()),
        provider: Some(provider),
        model: Some(LOCAL_MODEL.to_string()),
        context: ModelOffloadContextConfig {
            context_window: Some(200_000),
            ..Default::default()
        },
        ..Default::default()
    };
    config.validation.enabled = false;
    config
}

fn completed_response(id: &str) -> String {
    sse(vec![
        ev_response_created(id),
        ev_assistant_message(
            &format!("msg-{id}"),
            "The requested Hydex integration turn completed successfully.",
        ),
        ev_completed(id),
    ])
}

#[derive(Default)]
struct CapturedStepTools {
    initialized_snapshots: AtomicUsize,
}

struct CapturedStepSnapshot(usize);

impl ToolContributor for CapturedStepTools {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        _thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        Vec::new()
    }

    fn tools_for_step(
        &self,
        _session_store: &ExtensionData,
        _thread_store: &ExtensionData,
        step_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        let snapshot = step_store.get_or_init(|| {
            CapturedStepSnapshot(
                self.initialized_snapshots
                    .fetch_add(/*val*/ 1, Ordering::Relaxed),
            )
        });
        vec![snapshot]
    }
}

impl ToolExecutor for CapturedStepSnapshot {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("captured_step_snapshot")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Function(codex_tools::ResponsesApiTool {
            name: "captured_step_snapshot".to_string(),
            description: format!("Tool captured from step snapshot {}.", self.0),
            strict: false,
            parameters: codex_tools::JsonSchema::object(
                Default::default(),
                /*required*/ None,
                /*additional_properties*/ None,
            ),
            output_schema: None,
            defer_loading: None,
        })
    }

    fn handle<'a>(&'a self, _call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            Ok(Box::new(JsonToolOutput::new(json!({"snapshot": self.0}))) as Box<dyn ToolOutput>)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_offload_tool_plan_retains_captured_step_extension_inputs() -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": LOCAL_MODEL, "context_window": 200_000}]
        })))
        .mount(&local_server)
        .await;
    let response = mount_sse_once(&local_server, completed_response("local-snapshot")).await;
    let contributor = Arc::new(CapturedStepTools::default());
    let mut extensions = ExtensionRegistryBuilder::<Config>::new();
    extensions.tool_contributor(contributor.clone());
    let offload = model_offload_config(&local_server, /*enabled*/ true);
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_model_info_override("gpt-5.4", |model| model.tool_mode = Some(ToolMode::Direct))
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.submit_turn("retain the captured tools in the local request")
        .await?;

    let request = response.single_request();
    let body = request.body_json();
    let snapshot_tool = body["tools"]
        .as_array()
        .expect("model-visible tool list")
        .iter()
        .find(|tool| tool["name"] == "captured_step_snapshot")
        .expect("captured extension tool");
    assert_eq!(
        snapshot_tool,
        &json!({
            "type": "function",
            "name": "captured_step_snapshot",
            "description": "Tool captured from step snapshot 0.",
            "strict": false,
            "parameters": {"type": "object", "properties": {}}
        })
    );
    assert_eq!(contributor.initialized_snapshots.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_turn_discovers_context_before_local_sampling_without_primary_auth() -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("x-local-test-token", "local-only"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": LOCAL_MODEL,
                "context_window": 180_000,
                "effective_context_window_percent": 95,
                "auto_compact_token_limit": 162_000
            }]
        })))
        .expect(1)
        .mount(&local_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses/input_tokens"))
        .and(header("x-local-test-token", "local-only"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "response.input_tokens",
            "input_tokens": 123
        })))
        .expect(1)
        .mount(&local_server)
        .await;
    let local_responses = mount_sse_once(&local_server, completed_response("local-response")).await;
    let primary_responses =
        mount_sse_once(&primary_server, completed_response("primary-response")).await;

    let offload = model_offload_config(&local_server, /*enabled*/ true);
    let test = test_codex()
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.submit_turn("hello local model").await?;

    assert!(
        primary_responses.requests().is_empty(),
        "primary provider must not receive a local-routed turn"
    );
    let local_request = local_responses.single_request();
    assert_eq!(local_request.path(), "/v1/responses");
    assert_eq!(local_request.body_json()["model"], LOCAL_MODEL);

    let local_requests = local_server
        .received_requests()
        .await
        .expect("local server requests should be available");
    assert_eq!(local_requests.len(), 3);
    assert_eq!(local_requests[0].method.as_str(), "GET");
    assert_eq!(local_requests[0].url.path(), "/v1/models");
    assert!(
        !local_requests[0].headers.contains_key("authorization"),
        "local context discovery must not receive primary authorization"
    );
    assert_eq!(local_requests[1].method.as_str(), "POST");
    assert_eq!(local_requests[1].url.path(), "/v1/responses/input_tokens");
    assert!(!local_requests[1].headers.contains_key("authorization"));
    let counting_body: serde_json::Value = local_requests[1].body_json()?;
    let generation_body = local_request.body_json();
    for key in [
        "model",
        "input",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "reasoning",
        "text",
    ] {
        assert_eq!(
            counting_body.get(key),
            generation_body.get(key).filter(|value| !value.is_null()),
            "counter and generation use the same {key}"
        );
    }
    for key in ["stream", "store", "client_metadata", "prompt_cache_key"] {
        assert!(counting_body.get(key).is_none(), "count includes {key}");
    }
    assert_eq!(local_requests[2].method.as_str(), "POST");
    assert_eq!(local_requests[2].url.path(), "/v1/responses");

    local_server.verify().await;
    Ok(())
}

#[test_case::test_case(Some(181_000); "provider count crosses the auto compact threshold")]
#[test_case::test_case(Some(191_000); "full mode compacts locally at the effective window")]
#[test_case::test_case(None; "unsupported counter falls back to the estimate")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_input_token_count_can_compact_before_generation(
    first_count: Option<i64>,
) -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;
    let count_calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/responses/input_tokens"))
        .respond_with(move |_: &wiremock::Request| {
            let Some(first_count) = first_count else {
                return ResponseTemplate::new(404);
            };
            let count = if count_calls.fetch_add(1, Ordering::Relaxed) == 0 {
                first_count
            } else {
                500
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "object": "response.input_tokens",
                "input_tokens": count
            }))
        })
        .expect(if first_count.is_some() { 3 } else { 1 })
        .mount(&local_server)
        .await;
    let mut responses = Vec::new();
    if first_count.is_some() {
        responses.push(sse(vec![
            ev_response_created("summary"),
            ev_assistant_message("msg-summary", "Keep the recorded decision."),
            ev_completed("summary"),
        ]));
    }
    responses.push(completed_response("final"));
    let generation = mount_sse_sequence(&local_server, responses).await;

    let mut offload = model_offload_config(&local_server, /*enabled*/ true);
    offload.mode = codex_config::config_toml::ModelOffloadMode::Full;
    let test = test_codex()
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;
    test.submit_text_turn("Finish this short request.").await?;

    let requests = generation.requests();
    if first_count.is_some() {
        assert_eq!(requests.len(), 2);
        assert!(requests[1].body_contains_text("Keep the recorded decision."));
    } else {
        assert_eq!(requests.len(), 1);
    }
    assert!(
        primary_server
            .received_requests()
            .await
            .expect("primary requests")
            .iter()
            .all(|request| request.method.as_str() != "POST")
    );
    local_server.verify().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_offload_preserves_primary_turn_without_local_discovery() -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;
    let primary_responses =
        mount_sse_once(&primary_server, completed_response("primary-response")).await;

    let offload = model_offload_config(&local_server, /*enabled*/ false);
    let test = test_codex()
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.submit_turn("hello primary model").await?;

    let primary_request = primary_responses.single_request();
    assert_eq!(primary_request.path(), "/v1/responses");
    assert_eq!(primary_request.body_json()["model"], "gpt-5.5");
    assert!(
        local_server
            .received_requests()
            .await
            .expect("local server requests should be available")
            .is_empty(),
        "disabled offload must not probe or sample from the local provider"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_turn_without_discovered_or_configured_context_window_fails_before_sampling()
-> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": LOCAL_MODEL}]
        })))
        .expect(1)
        .mount(&local_server)
        .await;

    let mut offload = model_offload_config(&local_server, /*enabled*/ true);
    offload.context = ModelOffloadContextConfig::default();
    let test = test_codex()
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "this must not reach an unknown local context".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let error = wait_for_event(&test.codex, |event| matches!(event, EventMsg::Error(_))).await;
    let EventMsg::Error(error) = error else {
        panic!("expected missing local context error");
    };
    assert_eq!(
        error.message,
        "Cannot use model offload: the local endpoint did not advertise a context window and model_offload.context.context_window is not configured."
    );
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let local_requests = local_server
        .received_requests()
        .await
        .expect("local server requests should be available");
    assert!(!local_requests.is_empty(), "context discovery should run");
    assert!(
        local_requests
            .iter()
            .all(|request| request.method.as_str() == "GET"),
        "no local inference request may be sent without a known context window"
    );
    assert!(
        primary_server
            .received_requests()
            .await
            .expect("primary server requests should be available")
            .is_empty(),
        "missing local context must not silently reroute an ordinary turn"
    );

    let rollout_path = test
        .session_configured
        .rollout_path
        .as_ref()
        .expect("test thread should persist a rollout");
    let InitialHistory::Resumed(resumed) =
        codex_rollout::RolloutRecorder::get_rollout_history(rollout_path).await?
    else {
        panic!("expected persisted rollout history");
    };
    assert!(
        resumed.history.iter().all(|item| match item {
            RolloutItem::TurnContext(context) => !context.offload_ever_used,
            _ => true,
        }),
        "a refused local turn must not persist offload_ever_used"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_local_compaction_requires_context_before_compaction_request() -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;
    let discovery_count = Arc::new(AtomicUsize::new(0));

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(move |_request: &wiremock::Request| {
            let model = if discovery_count.fetch_add(1, Ordering::SeqCst) == 0 {
                json!({"id": LOCAL_MODEL, "context_window": 64_000})
            } else {
                json!({"id": LOCAL_MODEL})
            };
            ResponseTemplate::new(200).set_body_json(json!({"data": [model]}))
        })
        .expect(2)
        .mount(&local_server)
        .await;
    let local_responses = mount_sse_once(&local_server, completed_response("local-response")).await;

    let mut offload = model_offload_config(&local_server, /*enabled*/ true);
    offload.context = ModelOffloadContextConfig::default();
    let test = test_codex()
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.submit_turn("mark this thread as locally offloaded")
        .await?;
    assert_eq!(local_responses.requests().len(), 1);

    test.codex.submit(Op::Compact).await?;
    let error = wait_for_event(&test.codex, |event| matches!(event, EventMsg::Error(_))).await;
    let EventMsg::Error(error) = error else {
        panic!("expected missing local context error");
    };
    assert_eq!(
        error.message,
        "Cannot use model offload: the local endpoint did not advertise a context window and model_offload.context.context_window is not configured."
    );
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let local_requests = local_server
        .received_requests()
        .await
        .expect("local server requests should be available");
    assert_eq!(
        local_requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| request.url.path())
            .collect::<Vec<_>>(),
        ["/v1/responses/input_tokens", "/v1/responses"],
        "only the first turn may request a token count or generation"
    );
    assert!(
        primary_server
            .received_requests()
            .await
            .expect("primary server requests should be available")
            .is_empty(),
        "missing local context must not silently reroute manual local compaction"
    );
    local_server.verify().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_memory_consolidation_uses_memory_sampling_and_completed_output_gate() -> Result<()> {
    let primary_server = MockServer::start().await;
    let local_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": LOCAL_MODEL,
                "context_window": 64_000
            }]
        })))
        .expect(1)
        .mount(&local_server)
        .await;

    let local_responses = mount_sse_once(
        &local_server,
        sse(vec![
            ev_response_created("memory-response"),
            ev_assistant_message("msg-memory", "<think>broken memory output</think>"),
            ev_completed("memory-response"),
        ]),
    )
    .await;

    let mut offload = model_offload_config(&local_server, /*enabled*/ true);
    offload.memory_mode = ModelOffloadMemoryMode::Local;
    offload.validation.enabled = true;
    offload.validation.memory_temperature = Some(0.03);
    let test = test_codex()
        .with_session_source(SessionSource::Internal(
            InternalSessionSource::MemoryConsolidation,
        ))
        .with_config(move |config| config.model_offload = offload)
        .build_with_auto_env(&primary_server)
        .await?;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "consolidate memory".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;

    let error = wait_for_event(&test.codex, |event| matches!(event, EventMsg::Error(_))).await;
    let EventMsg::Error(error) = error else {
        panic!("expected local output validation error");
    };
    assert!(
        error
            .message
            .contains("Local model output failed sanity validation"),
        "unexpected error: {}",
        error.message
    );
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    assert!(
        primary_server
            .received_requests()
            .await
            .expect("primary server requests should be available")
            .is_empty(),
        "primary provider must not receive a local memory-consolidation turn"
    );
    let local_request = local_responses.single_request();
    assert_eq!(local_request.body_json()["model"], LOCAL_MODEL);
    assert_eq!(local_request.body_json()["temperature"], 0.03);
    let local_requests = local_server
        .received_requests()
        .await
        .expect("local server requests should be available");
    assert_eq!(local_requests[0].method.as_str(), "GET");
    assert_eq!(local_requests[0].url.path(), "/v1/models");
    assert_eq!(local_requests[1].method.as_str(), "POST");
    assert_eq!(local_requests[1].url.path(), "/v1/responses/input_tokens");
    assert_eq!(local_requests[2].method.as_str(), "POST");
    assert_eq!(local_requests[2].url.path(), "/v1/responses");
    local_server.verify().await;
    Ok(())
}

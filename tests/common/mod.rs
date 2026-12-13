
use lethetic::app::App;
use lethetic::config::Config;

pub fn setup_mock_app() -> App {
    let config = Config {
        server_url: "http://brainiac-nvidia:7210/v1/responses".to_string(),
        model: "Gemma-4-26B-TurboQuant-262k".to_string(),
        context_size: 2048,
        tool_wrapper: None,
        tool_profile: Default::default(),
        python_runtime: Default::default(),
        active_server: None,
        connection_kind: Default::default(),
        api_key: None,
        estimate_cost: None,
        pricing: None,
        input_cost_per_1m: None,
        output_cost_per_1m: None,
        enable_image_processing_tool: false,
        background_tasks: Default::default(),
        tool_calls: Default::default(),
        provider_retries: None,
        theme: None,
        model_servers: Vec::new(),
        thinking: None,
        extra_body: None,
        context_mode: None,
        watchers: Vec::new(),
        compact_at_percent: None,
        compact_target_percent: None,
        auto_approve: false,
        auto_approve_deny: Vec::new(),
        record_tokens: false,
        auto_continue: None,
        auto_continue_max: None,
        fresh_session_per_step: None,
        replay_thinking: None,
        review_screen_steps: None,
        check_timeout_secs: None,
        review_model: None,
        review_server: None,
        approval_reminder_secs: None,
        reviewer: false,
    };
    App::new(&config)
}

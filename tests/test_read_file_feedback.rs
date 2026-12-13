use lethetic::app::{App, BlockType};
use lethetic::config::Config;
use lethetic::icons;

#[test]
fn test_read_file_feedback_logic() {
    let config = Config {
        server_url: "http://brainiac-nvidia:7210/v1/responses".to_string(),
        model: "Gemma-4-26B-TurboQuant-262k".to_string(),
        context_size: 2048,
        tool_wrapper: None,
        tool_profile: Default::default(),
        python_runtime: Default::default(),
        python_invocation: Default::default(),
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
    let mut app = App::new(&config);

    let path = "test_file.rs";
    let content = "fn main() { println!(\"hello\"); }";

    // Simulate what happens in main.rs when read_file succeeds:
    // 1. Update latest file in context
    app.context_manager
        .update_latest_file(path.to_string(), content.to_string());

    // 2. Add the feedback segment (the part I added to main.rs)
    app.add_segment(
        format!(
            "\n{} File `{}` has been placed in context.\n",
            icons::SUCCESS,
            path
        ),
        BlockType::Text,
    );

    // VERIFY

    // New files go into active_files first; promoted to latest_files after >3 turns
    assert!(app.context_manager.active_files.contains_key(path));
    assert_eq!(
        app.context_manager.active_files.get(path).unwrap().content,
        content
    );

    // Check if UI feedback block was added
    let feedback_block = app
        .blocks
        .iter()
        .find(|b| b.content.contains("has been placed in context"));
    assert!(
        feedback_block.is_some(),
        "Feedback block should be present in app.blocks"
    );
    assert!(feedback_block.unwrap().content.contains(path));
    assert_eq!(feedback_block.unwrap().block_type, BlockType::Text);
}

pub(super) use jcode_provider_openai::websocket_health::{
    WEBSOCKET_FALLBACK_NOTICE, WEBSOCKET_FIRST_EVENT_TIMEOUT_SECS,
    classify_websocket_fallback_reason, is_stream_activity_event, is_websocket_activity_payload,
    is_websocket_fallback_notice, is_websocket_first_activity_payload,
    summarize_websocket_fallback_reason, websocket_activity_timeout_kind,
    websocket_cooldown_remaining, websocket_next_activity_timeout_secs_with_completion,
};

#[cfg(test)]
pub(super) use jcode_provider_openai::websocket_health::{
    clear_websocket_cooldown, normalize_transport_model, record_websocket_fallback,
    record_websocket_success, set_websocket_cooldown_for, websocket_next_activity_timeout_secs,
    websocket_remaining_timeout_secs,
};

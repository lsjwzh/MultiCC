use axum::http::Method;
use multicc_gateway::app::skydive_routes::{claim, Route};
use multicc_gateway::skydive::backend_bridge::{BackendBridge, BackendNotice};
use multicc_gateway::skydive::drivers::grounding::{
    crop_to_global, normalized_to_pixels, parse_grounding_point,
};
use multicc_gateway::skydive::protocol::{
    decode_audio, encode_audio, encode_control, AudioFrame, CODEC_PCM16_16K, KIND_UP,
};
use multicc_gateway::skydive::visual_ring::{VisualFrame, VisualRing};
use serde_json::{json, Value};

#[test]
fn skydive_http_contract_claims_all_config_routes() {
    assert_eq!(
        claim(&Method::GET, "/api/skydive/readiness"),
        Some(Route::Readiness)
    );
    assert_eq!(
        claim(&Method::GET, "/api/skydive/config"),
        Some(Route::ConfigGet)
    );
    assert_eq!(
        claim(&Method::PUT, "/api/skydive/config"),
        Some(Route::ConfigPut)
    );
    assert_eq!(
        claim(&Method::POST, "/api/skydive/probe"),
        Some(Route::Probe)
    );
}

#[test]
fn audio_frame_contract_uses_big_endian_header() {
    let frame = AudioFrame {
        kind: KIND_UP,
        codec: CODEC_PCM16_16K,
        gen_id: 7,
        seq: 0x01020304,
        pcm: vec![0, 1, 2, 3],
    };
    let bytes = encode_audio(&frame);
    assert_eq!(&bytes[..8], &[1, 1, 0, 7, 1, 2, 3, 4]);
    assert_eq!(decode_audio(&bytes).unwrap(), frame);
}

#[test]
fn control_frame_contract_flattens_fields_for_flutter_and_web() {
    let wire = encode_control(
        "action.confirm_required",
        json!({
            "confirmId": "42",
            "label": "删除临时文件",
            "expiresMs": 4500
        }),
    );
    let parsed: Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(parsed["t"], "action.confirm_required");
    assert_eq!(parsed["confirmId"], "42");
    assert_eq!(parsed["label"], "删除临时文件");
    assert_eq!(parsed["expiresMs"], 4500);
}

#[test]
fn visual_ring_keeps_twelve_frames_and_matches_anchor() {
    let mut ring = VisualRing::default();
    assert!(ring.is_empty());
    for pts in 0..13 {
        ring.push(VisualFrame {
            pts_us: pts * 100,
            jpeg: vec![pts as u8],
            logical_size: [800, 600],
        });
    }
    assert!(!ring.is_empty());
    assert_eq!(ring.len(), 12);
    assert_eq!(ring.by_anchor(Some(1_001)).unwrap().pts_us, 1_000);
    assert_eq!(ring.latest().unwrap().pts_us, 1_200);
}

#[test]
fn grounding_coordinate_normalization_and_crop_offset() {
    let pt = parse_grounding_point(r#"{"x": 500, "y": 250}"#).unwrap();
    let local = normalized_to_pixels(pt, 800.0, 600.0);
    assert_eq!(local, [400.0, 150.0]);
    let global = crop_to_global(local, [100.0, 50.0, 800.0, 600.0]);
    assert_eq!(global, [500.0, 200.0]);
}

#[tokio::test]
async fn backend_bridge_broadcasts_notices_to_subscribers() {
    let bridge = BackendBridge::default();
    let mut rx = bridge.subscribe();
    bridge.publish(BackendNotice {
        kind: "task.done".into(),
        session_id: "sess-1".into(),
        title: "编译完成".into(),
        summary: "全部测试已通过".into(),
    });
    let received = rx.recv().await.unwrap();
    assert_eq!(received.kind, "task.done");
    assert_eq!(received.title, "编译完成");
}

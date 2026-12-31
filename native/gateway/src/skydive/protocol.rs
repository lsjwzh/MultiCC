use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const HEADER_LEN: usize = 8;
pub const KIND_UP: u8 = 1;
pub const KIND_DOWN: u8 = 2;
pub const CODEC_PCM16_16K: u8 = 1;
pub const CODEC_PCM16_24K: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub kind: u8,
    pub codec: u8,
    pub gen_id: u16,
    pub seq: u32,
    pub pcm: Vec<u8>,
}

pub fn encode_audio(frame: &AudioFrame) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + frame.pcm.len());
    out.extend_from_slice(&[frame.kind, frame.codec]);
    out.extend_from_slice(&frame.gen_id.to_be_bytes());
    out.extend_from_slice(&frame.seq.to_be_bytes());
    out.extend_from_slice(&frame.pcm);
    out
}

pub fn decode_audio(bytes: &[u8]) -> Result<AudioFrame, &'static str> {
    if bytes.len() < HEADER_LEN {
        return Err("audio frame is shorter than 8-byte header");
    }
    Ok(AudioFrame {
        kind: bytes[0],
        codec: bytes[1],
        gen_id: u16::from_be_bytes([bytes[2], bytes[3]]),
        seq: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        pcm: bytes[8..].to_vec(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlFrame {
    pub t: String,
    #[serde(flatten)]
    pub body: Value,
}

/// Encode a flat control message `{"t": t, ...fields}` so both Flutter's top-level
/// decoder and Web's `frame.data || frame` fallback read identical fields.
pub fn encode_control(t: &str, body: Value) -> String {
    match body {
        Value::Object(mut map) => {
            let mut out = Map::with_capacity(map.len() + 1);
            out.insert("t".to_owned(), Value::String(t.to_owned()));
            out.append(&mut map);
            Value::Object(out).to_string()
        }
        other => serde_json::json!({ "t": t, "data": other }).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_big_endian_header() {
        let frame = AudioFrame {
            kind: KIND_UP,
            codec: CODEC_PCM16_16K,
            gen_id: 0x1234,
            seq: 0x01020304,
            pcm: vec![1, 2, 3],
        };
        assert_eq!(decode_audio(&encode_audio(&frame)).unwrap(), frame);
    }

    #[test]
    fn encode_control_flattens_object_payload() {
        let raw = encode_control(
            "session.state",
            serde_json::json!({"state": "active", "ttsGenId": 3}),
        );
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["t"], "session.state");
        assert_eq!(parsed["state"], "active");
        assert_eq!(parsed["ttsGenId"], 3);
    }
}

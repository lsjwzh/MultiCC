use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundingPoint {
    pub x: f32,
    pub y: f32,
    pub confidence: f32,
}

pub fn normalized_to_pixels(point: GroundingPoint, width: f32, height: f32) -> [f32; 2] {
    [
        point.x.clamp(0.0, 1000.0) * width / 1000.0,
        point.y.clamp(0.0, 1000.0) * height / 1000.0,
    ]
}

pub fn crop_to_global(point: [f32; 2], crop: [f32; 4]) -> [f32; 2] {
    [
        crop[0] + point[0].clamp(0.0, crop[2]),
        crop[1] + point[1].clamp(0.0, crop[3]),
    ]
}

pub fn parse_grounding_point(raw: &str) -> Option<GroundingPoint> {
    if let Ok(val) = serde_json::from_str::<Value>(raw.trim()) {
        if let (Some(x), Some(y)) = (
            val.get("x").and_then(Value::as_f64),
            val.get("y").and_then(Value::as_f64),
        ) {
            return Some(GroundingPoint {
                x: x as f32,
                y: y as f32,
                confidence: val
                    .get("confidence")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.85) as f32,
            });
        }
        if let Some(arr) = val.as_array() {
            if arr.len() >= 2 {
                if let (Some(x), Some(y)) = (arr[0].as_f64(), arr[1].as_f64()) {
                    return Some(GroundingPoint {
                        x: x as f32,
                        y: y as f32,
                        confidence: 0.85,
                    });
                }
            }
        }
    }
    let re = regex::Regex::new(r"(\d+(?:\.\d+)?)\s*[,，\s]\s*(\d+(?:\.\d+)?)").ok()?;
    let caps = re.captures(raw)?;
    let mut x: f32 = caps.get(1)?.as_str().parse().ok()?;
    let mut y: f32 = caps.get(2)?.as_str().parse().ok()?;
    if x <= 1.0 && y <= 1.0 && (raw.contains("0.") || raw.contains("1.0")) {
        x *= 1000.0;
        y *= 1000.0;
    }
    Some(GroundingPoint {
        x,
        y,
        confidence: 0.8,
    })
}

pub async fn locate(
    endpoint_url: &str,
    api_key: &str,
    model: &str,
    jpeg_base64: &str,
    target: &str,
) -> Result<GroundingPoint, String> {
    if endpoint_url.trim().is_empty() {
        return Err("未配置视觉 Grounding 接口地址".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| e.to_string())?;
    let url = if endpoint_url.ends_with("/chat/completions") {
        endpoint_url.to_owned()
    } else {
        format!("{}/chat/completions", endpoint_url.trim_end_matches('/'))
    };
    let mut req = client.post(url).json(&json!({
        "model": model,
        "temperature": 0.0,
        "max_tokens": 64,
        "messages": [
            {
                "role": "system",
                "content": "You are a GUI grounding locator. Given a screenshot and a target description, output ONLY JSON {\"x\": <0-1000>, \"y\": <0-1000>} representing the center point on a 0..1000 normalized grid."
            },
            {
                "role": "user",
                "content": [
                    {
                        "type": "image_url",
                        "image_url": { "url": format!("data:image/jpeg;base64,{jpeg_base64}") }
                    },
                    {
                        "type": "text",
                        "text": format!("Locate target: {target}")
                    }
                ]
            }
        ]
    }));
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Grounding HTTP {}", resp.status()));
    }
    let payload: Value = resp.json().await.map_err(|e| e.to_string())?;
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    parse_grounding_point(content).ok_or_else(|| "Grounding 未返回有效坐标".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_tuple_coordinates() {
        let p1 = parse_grounding_point(r#"{"x": 512, "y": 340}"#).unwrap();
        assert_eq!((p1.x as i32, p1.y as i32), (512, 340));
        let p2 = parse_grounding_point("<point>250, 750</point>").unwrap();
        assert_eq!((p2.x as i32, p2.y as i32), (250, 750));
    }
}

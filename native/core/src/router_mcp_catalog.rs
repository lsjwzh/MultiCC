use serde_json::Value;
use std::sync::OnceLock;

pub fn catalog(image_bridge: bool) -> Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    let mut catalog = CATALOG
        .get_or_init(|| {
            serde_json::from_str(include_str!("router_mcp_catalog.json"))
                .expect("valid Router MCP tools")
        })
        .clone();
    if !image_bridge {
        catalog["tools"]
            .as_array_mut()
            .expect("tool array")
            .retain(|tool| tool["name"] != "generate_image");
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_preserves_tool_order_and_the_legacy_alias() {
        let with_image = catalog(true);
        let without_image = catalog(false);
        let all = with_image["tools"].as_array().unwrap();
        assert_eq!(all.first().unwrap()["name"], "generate_image");
        assert_eq!(all.last().unwrap()["name"], "dispatch_slave");
        assert_eq!(without_image["tools"].as_array().unwrap(), &all[1..]);
        assert_eq!(without_image["hidden"][0]["name"], "request_user_input");
    }
}

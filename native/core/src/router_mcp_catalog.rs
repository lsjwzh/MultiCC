use serde_json::Value;
use std::sync::OnceLock;

pub fn catalog(image_bridge: bool) -> Value {
    catalog_for(image_bridge, cfg!(unix))
}

pub fn catalog_for(image_bridge: bool, desktop_tools: bool) -> Value {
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
    if !desktop_tools {
        catalog["tools"]
            .as_array_mut()
            .expect("tool array")
            .retain(|tool| {
                !matches!(
                    tool["name"].as_str(),
                    Some("desktop_inspect" | "desktop_snap" | "desktop_act")
                )
            });
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_preserves_tool_order_and_the_legacy_alias() {
        let with_image = catalog_for(true, true);
        let without_image = catalog_for(false, true);
        let without_desktop = catalog_for(false, false);
        let all = with_image["tools"].as_array().unwrap();
        assert_eq!(all.first().unwrap()["name"], "generate_image");
        assert_eq!(all.last().unwrap()["name"], "dispatch_slave");
        assert_eq!(without_image["tools"].as_array().unwrap(), &all[1..]);
        assert_eq!(without_image["hidden"][0]["name"], "request_user_input");
        assert!(!without_desktop["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| matches!(
                t["name"].as_str(),
                Some("desktop_inspect" | "desktop_snap" | "desktop_act")
            )));
    }
}

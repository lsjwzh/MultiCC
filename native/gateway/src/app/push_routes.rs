//! The push route cluster retired from `src/push/runtime.js`,
//! `src/push/channel-subscriptions.js`, `src/push/fcm-devices.js` and
//! `src/push/bark-devices.js`.
//!
//! Path matching, the Express OPTIONS answer, the `:id` decode, and dispatch to
//! the native browser/FCM/Bark/webhook/channel handlers live here.

#![allow(clippy::result_large_err)]

use axum::body::Body;
use axum::http::{Method, Response};
use serde_json::Value;

use crate::app::express::{self, RequestCtx};
use crate::app::App;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// `GET|HEAD /api/push/fcm`
    FcmGet,
    /// `POST /api/push/fcm`
    FcmRegister,
    /// `DELETE /api/push/fcm`
    FcmRemove,
    /// `POST /api/push/fcm/test`
    FcmTest,
    /// `GET|HEAD /api/push/bark-devices`
    BarkList,
    /// `POST /api/push/bark-devices`
    BarkAction,
    /// `GET|HEAD /api/push/channel-subscriptions`
    ChannelGet,
    /// `PUT /api/push/channel-subscriptions`
    ChannelReplace,
    /// `POST /api/push/channel-subscriptions`
    ChannelUpsert,
    /// `DELETE /api/push/channel-subscriptions/:id`
    ChannelRemove,
    /// `POST /api/push/test-channel`
    TestChannel,
    /// `POST /api/push/subscribe`
    SubscribePost,
    /// `DELETE /api/push/subscribe`
    SubscribeDelete,
    /// `POST /api/push/validate`
    ValidatePost,
    /// `POST /api/push/test`
    TestPost,
    /// `POST /api/push/notify`
    NotifyPost,
    /// `POST /api/push/test-bark`
    TestBarkPost,
    /// `POST /api/push/test-webhook`
    TestWebhookPost,
    /// Express's automatic OPTIONS union for the exact path.
    Options,
}

#[derive(Clone, Copy)]
enum Seg {
    Lit(&'static str),
    Param,
}
use Seg::{Lit, Param};

struct Layer {
    segs: &'static [Seg],
    method: &'static str,
    kind: Route,
}

/// Registration order of the retired handlers, as `mountRoutes` ran them in
/// `server.js`: FCM, then Bark, then plugin channels, then the runtime routes.
/// The order fixes the automatic OPTIONS `Allow` union.
static LAYERS: &[Layer] = &[
    // push.fcmDevices.mountRoutes(app, route)
    Layer {
        segs: &[Lit("push"), Lit("fcm")],
        method: "GET",
        kind: Route::FcmGet,
    },
    Layer {
        segs: &[Lit("push"), Lit("fcm")],
        method: "POST",
        kind: Route::FcmRegister,
    },
    Layer {
        segs: &[Lit("push"), Lit("fcm")],
        method: "DELETE",
        kind: Route::FcmRemove,
    },
    Layer {
        segs: &[Lit("push"), Lit("fcm"), Lit("test")],
        method: "POST",
        kind: Route::FcmTest,
    },
    // mountBarkDeviceRoutes(app, push.barkDevices, route)
    Layer {
        segs: &[Lit("push"), Lit("bark-devices")],
        method: "GET",
        kind: Route::BarkList,
    },
    Layer {
        segs: &[Lit("push"), Lit("bark-devices")],
        method: "POST",
        kind: Route::BarkAction,
    },
    // mountChannelSubscriptionRoutes(app, push.channelSubscriptions, route, …)
    Layer {
        segs: &[Lit("push"), Lit("channel-subscriptions")],
        method: "GET",
        kind: Route::ChannelGet,
    },
    Layer {
        segs: &[Lit("push"), Lit("channel-subscriptions")],
        method: "PUT",
        kind: Route::ChannelReplace,
    },
    Layer {
        segs: &[Lit("push"), Lit("channel-subscriptions")],
        method: "POST",
        kind: Route::ChannelUpsert,
    },
    Layer {
        segs: &[Lit("push"), Lit("channel-subscriptions"), Param],
        method: "DELETE",
        kind: Route::ChannelRemove,
    },
    Layer {
        segs: &[Lit("push"), Lit("test-channel")],
        method: "POST",
        kind: Route::TestChannel,
    },
    // the runtime routes
    Layer {
        segs: &[Lit("push"), Lit("subscribe")],
        method: "POST",
        kind: Route::SubscribePost,
    },
    Layer {
        segs: &[Lit("push"), Lit("subscribe")],
        method: "DELETE",
        kind: Route::SubscribeDelete,
    },
    Layer {
        segs: &[Lit("push"), Lit("validate")],
        method: "POST",
        kind: Route::ValidatePost,
    },
    Layer {
        segs: &[Lit("push"), Lit("test")],
        method: "POST",
        kind: Route::TestPost,
    },
    Layer {
        segs: &[Lit("push"), Lit("notify")],
        method: "POST",
        kind: Route::NotifyPost,
    },
    Layer {
        segs: &[Lit("push"), Lit("test-bark")],
        method: "POST",
        kind: Route::TestBarkPost,
    },
    Layer {
        segs: &[Lit("push"), Lit("test-webhook")],
        method: "POST",
        kind: Route::TestWebhookPost,
    },
];

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn layer_matches(segs: &[Seg], parts: &[&str]) -> bool {
    segs.len() == parts.len()
        && segs.iter().zip(parts).all(|(seg, part)| match seg {
            Seg::Lit(name) => part.eq_ignore_ascii_case(name),
            Seg::Param => !part.is_empty(),
        })
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if method.as_str() == "OPTIONS" {
        return LAYERS
            .iter()
            .any(|layer| layer_matches(layer.segs, &parts))
            .then_some(Route::Options);
    }
    let wanted = if method.as_str() == "HEAD" {
        "GET"
    } else {
        method.as_str()
    };
    LAYERS
        .iter()
        .find(|layer| layer.method == wanted && layer_matches(layer.segs, &parts))
        .map(|layer| layer.kind)
}

/// Express's automatic OPTIONS body and `Allow` header: the union of the
/// methods registered on this exact path, each `GET` followed by `HEAD`, in
/// registration order.
pub fn allow_for(path: &str) -> Option<String> {
    let parts = segments(path)?;
    let mut methods: Vec<&'static str> = Vec::new();
    let mut matched = false;
    for layer in LAYERS {
        if !layer_matches(layer.segs, &parts) {
            continue;
        }
        matched = true;
        if !methods.contains(&layer.method) {
            methods.push(layer.method);
        }
        if layer.method == "GET" && !methods.contains(&"HEAD") {
            methods.push("HEAD");
        }
    }
    matched.then(|| methods.join(","))
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow`, for the
/// front-door union across clusters (`super::OPTIONS_SOURCES`).
pub fn options_share(path: &str) -> Option<String> {
    allow_for(path)
}

fn part<'a>(parts: &[&'a str], index: usize) -> &'a str {
    parts.get(index).copied().unwrap_or("")
}

fn decoded(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

pub async fn handle(
    app: &std::sync::Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    match route {
        Route::Options => {
            let allow = allow_for(&ctx.path).unwrap_or_default();
            return express::send(
                ctx,
                200,
                "text/html; charset=utf-8",
                allow.clone().into_bytes(),
                &[("Allow", allow.as_str())],
            );
        }
        Route::BarkList => return super::notification_reads::bark_list(app, ctx).await,
        Route::ChannelGet => return super::web_push::native_channels::channel_get(app, ctx).await,
        Route::FcmGet => return super::web_push::native_channels::fcm_status(app, ctx).await,
        Route::TestChannel => {
            return super::web_push::native_channels::test_channel(app, ctx, body).await
        }
        Route::FcmTest => return super::web_push::native_channels::fcm_test(app, ctx, body).await,
        Route::NotifyPost | Route::TestPost | Route::TestBarkPost | Route::TestWebhookPost => {
            return super::web_push::action(app, ctx, route, body).await;
        }
        _ => {}
    }
    let write =
        ctx.method == Method::POST || ctx.method == Method::PUT || ctx.method == Method::DELETE;
    let _serialized = if write {
        Some(app.push_write.lock().await)
    } else {
        None
    };
    match route {
        Route::SubscribePost | Route::SubscribeDelete | Route::ValidatePost => {
            super::web_push::subscription(&app.data_root, ctx, route, body).await
        }
        Route::BarkAction => super::notification_reads::bark_action(app, ctx, body).await,
        Route::ChannelReplace => {
            super::web_push::native_channels::channel_replace(app, ctx, body).await
        }
        Route::ChannelUpsert => {
            super::web_push::native_channels::channel_upsert(app, ctx, body).await
        }
        Route::ChannelRemove => {
            let parts = segments(&ctx.path).unwrap_or_default();
            let id = match decoded(ctx, part(&parts, 2)) {
                Ok(value) => value,
                Err(response) => return response,
            };
            super::web_push::native_channels::channel_remove(app, ctx, &id).await
        }
        Route::FcmRegister => super::web_push::native_channels::fcm_register(app, ctx, body).await,
        Route::FcmRemove => super::web_push::native_channels::fcm_remove(app, ctx, body).await,
        Route::Options
        | Route::BarkList
        | Route::ChannelGet
        | Route::FcmGet
        | Route::TestChannel
        | Route::FcmTest
        | Route::NotifyPost
        | Route::TestPost
        | Route::TestBarkPost
        | Route::TestWebhookPost => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(path: &str) -> String {
        allow_for(path).unwrap_or_else(|| panic!("no layer matches {path}"))
    }

    #[test]
    fn claims_the_eighteen_paths() {
        assert_eq!(claim(&Method::GET, "/api/push/fcm"), Some(Route::FcmGet));
        assert_eq!(claim(&Method::HEAD, "/api/push/fcm"), Some(Route::FcmGet));
        assert_eq!(
            claim(&Method::POST, "/api/push/fcm"),
            Some(Route::FcmRegister)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/push/fcm"),
            Some(Route::FcmRemove)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/fcm/test"),
            Some(Route::FcmTest)
        );
        assert_eq!(
            claim(&Method::GET, "/api/push/bark-devices"),
            Some(Route::BarkList)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/bark-devices"),
            Some(Route::BarkAction)
        );
        assert_eq!(
            claim(&Method::GET, "/api/push/channel-subscriptions"),
            Some(Route::ChannelGet)
        );
        assert_eq!(
            claim(&Method::PUT, "/api/push/channel-subscriptions"),
            Some(Route::ChannelReplace)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/channel-subscriptions"),
            Some(Route::ChannelUpsert)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/push/channel-subscriptions/chs_1"),
            Some(Route::ChannelRemove)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/test-channel"),
            Some(Route::TestChannel)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/subscribe"),
            Some(Route::SubscribePost)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/push/subscribe"),
            Some(Route::SubscribeDelete)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/validate"),
            Some(Route::ValidatePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/test"),
            Some(Route::TestPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/notify"),
            Some(Route::NotifyPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/test-bark"),
            Some(Route::TestBarkPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/test-webhook"),
            Some(Route::TestWebhookPost)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/push/notify"),
            Some(Route::Options)
        );
    }

    #[test]
    fn options_allow_is_the_registration_order_union() {
        assert_eq!(allow("/api/push/fcm"), "GET,HEAD,POST,DELETE");
        assert_eq!(allow("/api/push/fcm/test"), "POST");
        assert_eq!(allow("/api/push/bark-devices"), "GET,HEAD,POST");
        assert_eq!(
            allow("/api/push/channel-subscriptions"),
            "GET,HEAD,PUT,POST"
        );
        assert_eq!(allow("/api/push/channel-subscriptions/chs_1"), "DELETE");
        assert_eq!(allow("/api/push/subscribe"), "POST,DELETE");
        for path in [
            "/api/push/validate",
            "/api/push/test",
            "/api/push/notify",
            "/api/push/test-bark",
            "/api/push/test-webhook",
            "/api/push/test-channel",
        ] {
            assert_eq!(allow(path), "POST", "{path}");
        }
        assert_eq!(allow_for("/api/push/health"), None);
        assert_eq!(allow_for("/api/push/vapid-key"), None);
    }

    #[test]
    fn channel_id_route_never_swallows_the_bare_path() {
        // The bare collection has no DELETE and the item path has no PUT/POST.
        assert_eq!(
            claim(&Method::DELETE, "/api/push/channel-subscriptions"),
            None
        );
        assert_eq!(
            claim(&Method::PUT, "/api/push/channel-subscriptions/chs_1"),
            None
        );
        assert_eq!(
            claim(&Method::POST, "/api/push/channel-subscriptions/chs_1"),
            None
        );
        assert_eq!(
            claim(&Method::GET, "/api/push/channel-subscriptions/chs_1"),
            None
        );
        // The literal tails do not swallow each other.
        assert_eq!(claim(&Method::POST, "/api/push/test-bark/x"), None);
        assert_eq!(claim(&Method::POST, "/api/push/test-channel/x"), None);
        assert_eq!(claim(&Method::GET, "/api/push/fcm/test"), None);
    }

    #[test]
    fn the_claims_do_not_shadow_host_read_or_other_families() {
        for (method, path) in [
            ("GET", "/api/push/vapid-key"),
            ("GET", "/api/push/health"),
            ("GET", "/api/push"),
            ("POST", "/api/push/health"),
            ("GET", "/api/settings/notify"),
        ] {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            assert_eq!(claim(&method, path), None, "{method} {path}");
        }
    }

    #[test]
    fn trailing_slash_and_case_follow_express() {
        assert_eq!(
            claim(&Method::POST, "/api/push/notify/"),
            Some(Route::NotifyPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/Push/Notify"),
            Some(Route::NotifyPost)
        );
        assert_eq!(claim(&Method::POST, "/API/push/notify"), None);
        assert_eq!(claim(&Method::POST, "/api/push//notify"), None);
        assert_eq!(
            claim(&Method::DELETE, "/api/push/channel-subscriptions/%20"),
            Some(Route::ChannelRemove)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/push/channel-subscriptions/"),
            None,
            "the trailing slash belongs to the bare collection"
        );
    }
}

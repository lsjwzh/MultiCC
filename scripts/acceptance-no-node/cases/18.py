from fixtures.im_channels import PEERS, PLATFORMS, TOKEN, Peer
from wire import json_response


def rows(peer):
    return peer.snapshot()[1]


def run(ctx):
    peer = Peer()
    with ctx.fixture(peer.handler) as url:
        with ctx.case("channel-inbound-outbound"):
            binary = ctx.root / "im-claude"
            binary.write_bytes((ctx.here / "fixtures" / "claude").read_bytes())
            binary.chmod(0o700)
            env = {f"MULTICC_IM_{platform.upper()}_API": url for platform in PLATFORMS}
            env["MULTICC_CLAUDE_BIN"] = str(binary)
            ctx.gateway(env=env)

            for platform, (sender, conversation) in PEERS.items():
                path = f"/api/{platform}"
                config = {"allowedSender": sender, "allowedConversation": conversation}
                if platform == "feishu":
                    config.update(appId="cli_fixture", appSecret="isolated-secret", domain="feishu")
                else:
                    config["botToken"] = TOKEN
                    if platform == "slack":
                        config["appToken"] = "xapp-isolated"
                json_response(ctx, "POST", path + "/config", config)
                public = json_response(ctx, "GET", path + "/config")
                ctx.require(TOKEN not in str(public) and "isolated-secret" not in str(public),
                            f"{platform} credentials are masked")
                created = json_response(ctx, "PUT", path + "/gateway", {"cli": "claude"})
                ctx.require(created["type"] == "gateway" and created["cli"] == "claude",
                            f"{platform} uses the persisted gateway session")
                json_response(ctx, "POST", path + "/start", {})
            ctx.wait(lambda: len([row for row in rows(peer) if row[3]]) >= len(PLATFORMS),
                     "an actual reply on all five messaging transports", timeout=30)
            first = rows(peer)
            ctx.require(len(first) == 5 and {row[0] for row in first} == set(PLATFORMS),
                        "every protocol produces one reply, unauthorised input produces none")
            for platform, target, text, good in first:
                expected = "fixture first" if platform == "telegram" else "/help"
                ctx.require(good and target == PEERS[platform][1] and expected in text,
                            f"{platform} reply has its source recipient and expected content")
            ctx.require(not peer.snapshot()[2], "every wire handler validated credentials and payloads")
            transcript = ctx.home / "claude-protocol.log"
            ctx.require("channel prompt" in transcript.read_text() and "DENIED" not in transcript.read_text(),
                        "the authorized Telegram input ran through the real Claude stream protocol")
            rejected = ctx.http("POST", "/api/telegram/send",
                                {"target": "telegram", "chatId": 90, "text": "DENIED"})
            ctx.require(rejected.status == 400 and "binding" in rejected.text,
                        "manual target override cannot leave the configured conversation")

        with ctx.case("channel-reconnect"):
            peer.update(1)
            ctx.wait(lambda: len([row for row in rows(peer) if row[3]]) >= 10,
                     "poll failures, socket reconnects and the failed send all recover", timeout=35)
            inputs, output, errors, connections, acknowledgments = peer.snapshot()
            recovered = output[5:]
            success = [row for row in recovered if row[3]]
            failed = [row for row in recovered if not row[3]]
            ctx.require(len(success) == 5 and {row[0] for row in success} == set(PLATFORMS),
                        "replayed events do not trigger duplicate replies and new events reach each channel")
            ctx.require(len(failed) == 1 and failed[0][0] == "telegram"
                        and any(row[:3] == failed[0][:3] for row in success),
                        "outbound HTTP refusal retries the same correlated reply")
            ctx.require(all(row[1] == PEERS[row[0]][1] and "运行中" in row[2] for row in success),
                        "the post-reconnect recipients and content match the new events")
            ctx.require(connections == {"discord": 2, "slack": 2, "feishu": 2}
                        and set(peer.poll_failures) == {"wechat", "telegram"} and not errors,
                        "both HTTP transports disconnect and all socket transports negotiate again")
            ctx.require(any(row == ("slack", "2", False) for row in acknowledgments)
                        and any(row == ("feishu", "2", False) for row in acknowledgments),
                        "replayed socket deliveries still receive protocol acknowledgements")
            ctx.require(any(path.endswith("getUpdates") and phase == 1 and cursor == 104
                            for path, phase, cursor in inputs)
                        and any(path.endswith("getupdates") and phase == 1 and cursor == "wx-1"
                                for path, phase, cursor in inputs),
                        "polling resumes from each last committed cursor")
            for platform in PLATFORMS:
                json_response(ctx, "POST", f"/api/{platform}/stop", {})
                stopped = json_response(ctx, "GET", f"/api/{platform}/status")
                ctx.require(not stopped["running"] and not stopped["chatConnected"],
                            f"{platform} stops through the public gateway entry")
            ctx.wait(peer.sockets_closed, "stopping the bridges closes the three production socket connections")
            peer.update(2)
            ctx.restart()
            for platform in ("wechat", "telegram"):
                json_response(ctx, "POST", f"/api/{platform}/start", {})
            ctx.wait(lambda: {path.rsplit("/", 1)[-1] for path, phase, cursor in peer.snapshot()[0]
                              if phase == 2 and cursor in ("wx-2", 105)} >= {"getupdates", "getUpdates"},
                     "a process replacement uses the persisted long-poll cursors")
            ctx.wait(lambda: any(path.endswith("getupdates") and phase == 2 and cursor == "wx-3"
                                 for path, phase, cursor in peer.snapshot()[0]),
                     "replayed WeChat batch was committed after process replacement")
            ctx.require(len(rows(peer)) == len(output), "a daemon restart does not resend committed replies")
            for platform in ("wechat", "telegram"):
                json_response(ctx, "POST", f"/api/{platform}/stop", {})

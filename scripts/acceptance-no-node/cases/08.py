from pathlib import Path
import runpy

model = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))
SESSIONS = ("history-rotation", "usage-attribution")


def run(ctx):
    with ctx.case("history-replay-rotation"):
        model["setup"](ctx, sessions=SESSIONS)
        with model["chat"](ctx, SESSIONS[0]) as ws:
            ws.until("session_queue")
            ctx.require(model["turn"](ws, "rotate-me") == "reply:rotate-me", "source conversation")
            ws.send(type="clear_history", preserveHistory=True)
            ws.until("native_context_rotated", reject=("error", "native_context_rotation_rejected"))
            ctx.require(model["turn"](ws, "after-rotation") == "reply:after-rotation", "turn on rotated context")
        ctx.restart()
        with model["chat"](ctx, SESSIONS[0]) as ws:
            rows = ws.until("chat_history")["messages"]
            ctx.require([r["content"] for r in rows if r["role"] in ("assistant", "user")] ==
                        ["rotate-me", "reply:rotate-me", "after-rotation", "reply:after-rotation"],
                        "rotated and original turns replay once and in order")
    with ctx.case("usage-attribution"):
        model["setup"](ctx, sessions=SESSIONS)
        with model["chat"](ctx, SESSIONS[1]) as ws:
            # The gateway may omit chat_history for a brand-new, empty room.
            pages = []
            def collect_history(frame):
                if frame.get("type") == "chat_history":
                    pages.append(frame)
            ws.until("session_queue", observe=collect_history)
            ctx.require(all(page["messages"] == [] for page in pages), "usage room starts with empty history")
            for page in pages:
                totals = page.get("tokenUsage")
                ctx.require(totals is None or (isinstance(totals, dict) and totals.get("turnCount") == 0),
                            "fresh usage room starts with zero completed turns")
            model["turn"](ws, "usage-check")
        with model["chat"](ctx, SESSIONS[1]) as ws:
            page = ws.until("chat_history")
            matches = [r for r in page["messages"] if r.get("content") == "reply:usage-check"]
            ctx.require(len(matches) == 1, "usage-check produced exactly one replayed answer")
            row = matches[0]
            usage = row.get("usage")
            ctx.require(row["role"] == "assistant" and isinstance(usage, dict)
                        and usage.get("input_tokens") == 11 and usage.get("output_tokens") == 3,
                        "provider tokens assigned to assistant message")
            totals = page.get("tokenUsage")
            ctx.require(isinstance(totals, dict),
                        f"usage-attribution chat_history.tokenUsage after one completed Claude turn: {totals!r}")
            ctx.require(totals.get("turnCount") == 1, "one completed turn counted in the new usage room")

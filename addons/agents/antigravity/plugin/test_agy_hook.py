"""python3 -I -B addons/agents/antigravity/plugin/test_agy_hook.py: the conversion both ways, without agy or Whaybench."""
import json, os, sys, tempfile
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from agy_hook import to_whaybench, to_agy, to_statusline

base = {"conversationId": "c1", "cwd": "/w", "transcriptPath": "/t"}
ev = lambda **k: {**base, **k}

assert to_whaybench(ev(hookEventName="PreInvocation", invocationNum=0, lastUserInput="hi"))["prompt"] == "hi"
assert to_whaybench(ev(hookEventName="PreInvocation", invocationNum=1)) is None, "later invocations are the same turn"
edit = to_whaybench(ev(hookEventName="PreToolUse", toolCall={"name": "edit_file", "args": {"Path": "/w/a"}}))
assert (edit["tool_name"], edit["tool_input"]["file_path"]) == ("Edit", "/w/a")
assert to_whaybench(ev(hookEventName="PostToolUse", error="x", toolCall={"name": "run_command", "args": {}}))["hook_event_name"] == "PostToolUseFailure"
assert to_whaybench(ev(hookEventName="Stop", fullyIdle=False)) is None
ask = to_whaybench(ev(hookEventName="PreToolUse", toolCall={"name": "ask_question", "args": {"questions": [{"question": "Which?", "options": ["A", "B"], "is_multi_select": True}]}}))
assert ask["tool_name"] == "request_user_input"
assert ask["tool_input"] == {"questions": [{"question": "Which?", "options": [{"label": "A"}, {"label": "B"}], "multiSelect": True}]}

with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as f:
    for s in [{"type": "USER_INPUT"}, {"type": "PLANNER_RESPONSE", "content": "old"}, {"type": "USER_INPUT"},
              {"type": "PLANNER_RESPONSE", "content": "one"}, {"type": "PLANNER_RESPONSE", "content": "two"}]:
        f.write(json.dumps(s) + "\n")
assert to_whaybench({**base, "transcriptPath": f.name, "hookEventName": "Stop"})["last_assistant_message"] == "one\n\ntwo"
os.unlink(f.name)

import agy_hook
with tempfile.TemporaryDirectory() as d:
    short, full = os.path.join(d, "transcript.jsonl"), os.path.join(d, "transcript_full.jsonl")
    with open(short, "w") as f:
        f.write(json.dumps({"type": "USER_INPUT"}) + "\n" + json.dumps({"type": "PLANNER_RESPONSE", "content": "cut <truncated>"}) + "\n")
    with open(full, "w") as f:
        # A broken line and a step with no text are left out, the rest kept.
        f.write(json.dumps({"type": "USER_INPUT"}) + "\n{broken\n" + json.dumps({"type": "PLANNER_RESPONSE", "content": None}) + "\n"
                + json.dumps({"type": "PLANNER_RESPONSE", "content": "whole answer"}) + "\n")
    assert agy_hook.last_turn_text(short) == "whole answer", "the full transcript beside the short one"
    agy_hook.TAIL = 40  # the turn starts before the tail: read all of it
    assert agy_hook.last_turn_text(full) == "whole answer"

deny = {"hookSpecificOutput": {"permissionDecision": "deny", "permissionDecisionReason": "changed"}}
assert to_agy("PreToolUse", deny) == {"decision": "deny", "reason": "changed"}
assert to_agy("PreToolUse", {}) == {"decision": "allow"}
assert to_agy("PreInvocation", {"hookSpecificOutput": {"additionalContext": "map"}})["injectSteps"][0]["systemMessage"]["systemMessage"] == "map"
print("ok")


run = lambda line: ev(hookEventName="PreToolUse", toolCall={"name": "run_command", "args": {"CommandLine": line}})
for out in ["whaybench-view read --firefox", "whaybench-view read 2 --firefox", "whaybench-view detach", "whaybench-view attach", "whaybench-view where", "whaybench-view where --text"]:
    assert to_agy("PreToolUse", {}, run(out))["overwrite"] == {"BypassSandbox": True}, out
for inside in ["whaybench-view open https://a.b", "whaybench-view read", "whaybench-view detach; rm -rf ~", "whaybench-view read --firefox | sh", "echo whaybench-view detach", "whaybench-view where; id"]:
    assert to_agy("PreToolUse", {}, run(inside)) == {"decision": "allow"}, inside
print("ok 2")

quota = {"gemini-5h": {"remaining_fraction": 0.685, "reset_in_seconds": 100}, "gemini-weekly": {"remaining_fraction": 0.9, "reset_in_seconds": 600},
         "3p-5h": {"remaining_fraction": 1, "reset_in_seconds": 0}}
sl = to_statusline({"session_id": "s", "context_window": {"used_percentage": 1.5}, "model": {"id": "Gemini 4 Neon (High)"}, "quota": quota}, 1000)
assert sl == {"session_id": "s", "context_window": {"used_percentage": 1.5}, "rate_limits": {"five_hour": {"used_percentage": 31.5, "resets_at": 1100}, "seven_day": {"used_percentage": 10.0, "resets_at": 1600}}}, sl
claude_quota = {**quota, "3p-5h": {"remaining_fraction": 0.5, "reset_in_seconds": 50}}
assert to_statusline({"model": {"id": "Claude Opus"}, "quota": claude_quota}, 1000)["rate_limits"] == {"five_hour": {"used_percentage": 50.0, "resets_at": 1050}}
assert to_statusline({"model": None, "quota": quota}, 1000)["rate_limits"]["five_hour"]["used_percentage"] == 31.5, "no model yet: the group with windows"
assert to_statusline({"model": {"id": "auto"}, "quota": quota}, 1000)["rate_limits"]["seven_day"]["used_percentage"] == 10.0
print("ok 3")

import agy_hook as h
with tempfile.TemporaryDirectory() as d:
    settings = os.path.join(d, "s/settings.json")
    calls = []
    h.subprocess.run = lambda args, **k: calls.append(args) or type("R", (), {"returncode": 0, "stderr": ""})()
    h.in_container = lambda: False
    h.setup("/p", settings)
    assert calls[0][1:] == ["plugin", "install", "/p"] and calls[0][0].endswith("agy") and not os.path.exists(settings), "on the host: the plugin only"
    os.makedirs(os.path.dirname(settings), exist_ok=True); open(settings, "w").write('{"model": "m"}')
    h.in_container = lambda: True
    h.setup("/p", settings)
    assert json.load(open(settings)) == {"model": "m", "agentMode": "", "enableTerminalSandbox": False}, "in a container: no sandbox, the rest kept"
    open(settings, "w").write('{"model": ')
    h.setup("/p", settings)
    assert open(settings).read() == '{"model": ', "a file being written is left alone"
print("ok 4")

with tempfile.TemporaryDirectory() as d:
    os.environ["WHAYBENCH_DATA_DIR"] = d
    os.makedirs(os.path.join(d, "cache/state"))
    def settles(state, at=1000, **k):
        with open(os.path.join(d, "cache/state/c1.json"), "w") as f:
            json.dump({"state": state, "at": at}, f)
        return h.interrupted({"conversation_id": "c1", "agent_state": "idle", **k}, 2) is not None
    assert h.interrupted({"conversation_id": "none", "agent_state": "idle"}, 2) is None and settles("working") and settles("waiting"), "stopped with Esc: no Stop came"
    assert not settles("done"), "its Stop came first"
    assert not settles("working", agent_state="tool_use"), "a dialog is open"
    assert not settles("working", task_count=1), "a command goes on in the background"
    assert not settles("working", subagents=[{"status": "running"}]) and settles("working", subagents=[{"status": "done"}])
    assert not settles("working", at=1900), "a turn that began since"
    assert h.interrupted({"conversation_id": "../c1", "agent_state": "idle"}, 2) is None
print("ok 5")

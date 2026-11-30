#!/usr/bin/env python3
"""Antigravity CLI (agy) hooks -> `whaybench hook antigravity`.

agy gives its hooks camelCase events (conversationId, hookEventName, toolCall) and reads injectSteps / decision back.
Whaybench reads Claude Code's shape (session_id, hook_event_name, tool_name, tool_input) and answers with
hookSpecificOutput. This script turns one into the other both ways. It does nothing outside a Whaybench Antigravity
tab: the plugin's hooks run in every agy session.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import time

AGENT = "antigravity"

# agy tool -> Claude Code tool Whaybench knows. The docs name the first ones; agy 1.5.20's transcripts show the others.
TOOLS = {
    "run_command": "Bash",
    "view_file": "Read", "read_file": "Read",
    "write_to_file": "Write", "write_file": "Write",
    "replace_file_content": "Edit", "multi_replace_file_content": "Edit", "edit_file": "Edit",
    # Held back like Codex's question: Whaybench shows it in the answer panel and sends the answer as a prompt.
    "ask_question": "request_user_input",
}
# The argument that names the file, by either naming.
FILE_ARGS = ("Path", "TargetFile", "AbsolutePath")


def neutral(name):
    # PreToolUse needs a decision; `allow` hands the call on to agy's own permission rules.
    return {"decision": "allow"} if name == "PreToolUse" else {}


TAIL = 2 * 1024 * 1024


def read_steps(path, tail):
    """The transcript's steps (one JSON object per line), from its last `tail` bytes or all of it; broken lines left out."""
    try:
        with open(path, "rb") as f:
            if tail:
                f.seek(0, os.SEEK_END)
                f.seek(max(0, f.tell() - tail))
            lines = f.read().decode("utf-8", "replace").splitlines()
    except OSError:
        return []
    steps = []
    for line in lines[1:] if tail else lines:  # the first line of a tail is cut in two
        try:
            step = json.loads(line)
        except ValueError:
            continue
        if isinstance(step, dict):
            steps.append(step)
    return steps


def last_turn_text(path):
    """The model's text since the person's last input, from agy's transcript."""
    # transcript.jsonl cuts long text short ("truncated_fields"); transcript_full.jsonl beside it keeps it whole.
    full = path.replace("transcript.jsonl", "transcript_full.jsonl") if path.endswith("/transcript.jsonl") else path
    path = full if os.path.exists(full) else path
    # A long conversation's file runs to tens of MB: its end holds the turn, unless the turn alone is longer.
    steps = read_steps(path, TAIL)
    if not any(s.get("type") == "USER_INPUT" for s in steps):
        steps = read_steps(path, 0)
    start = max((i for i, s in enumerate(steps) if s.get("type") == "USER_INPUT"), default=-1)
    parts = [s["content"].strip() for s in steps[start + 1:] if s.get("type") == "PLANNER_RESPONSE" and isinstance(s.get("content"), str)]
    return "\n\n".join(p for p in parts if p)


def to_whaybench(ev):
    """The event in Claude Code's shape, or None when Whaybench has nothing to do with it."""
    name = ev.get("hookEventName")
    out = {"session_id": ev.get("conversationId"), "cwd": ev.get("cwd"), "transcript_path": ev.get("transcriptPath")}
    if name == "SessionStart":
        out.update(hook_event_name="SessionStart", source="startup")
    elif name == "PreInvocation":
        # One invocation is one turn the person started; later ones in the same turn carry on from tool results.
        if ev.get("invocationNum", 0) != 0:
            return None
        out.update(hook_event_name="UserPromptSubmit", prompt=ev.get("lastUserInput") or "")
    elif name in ("PreToolUse", "PostToolUse"):
        call = ev.get("toolCall") or {}
        args = call.get("args") or {}
        tool = TOOLS.get(call.get("name"), call.get("name") or "")
        tool_input = dict(args)
        path = next((args[k] for k in FILE_ARGS if isinstance(args.get(k), str)), None)
        if tool in ("Read", "Write", "Edit") and path:
            tool_input["file_path"] = path
        if tool == "Bash":
            tool_input["command"] = args.get("CommandLine", "")
        if tool == "request_user_input":
            # agy: options are strings and is_multi_select; the answer panel reads {label} objects and multiSelect.
            tool_input = {"questions": [{
                "question": q.get("question", ""),
                "options": [o if isinstance(o, dict) else {"label": str(o)} for o in q.get("options") or []],
                "multiSelect": bool(q.get("is_multi_select")),
            } for q in args.get("questions") or []]}
        failed = name == "PostToolUse" and ev.get("error")
        out.update(hook_event_name="PostToolUseFailure" if failed else name, tool_name=tool, tool_input=tool_input)
    elif name == "Stop":
        # Not idle yet (a subagent or a continuation goes on): the turn is not over.
        if ev.get("fullyIdle") is False:
            return None
        out.update(hook_event_name="Stop", last_assistant_message=last_turn_text(ev.get("transcriptPath") or ""))
    else:
        return None
    return out


# The view commands that find the panel's Firefox by its process (read --firefox and where read it through D-Bus too), which agy's sandbox cannot see (its own process
# namespace): they run outside it. Nothing chained after them.
OUTSIDE = re.compile(r"whaybench-view\s+(detach|attach|where(\s[^;&|`$<>()\\\n]*)?|read\s[^;&|`$<>()\\\n]*--firefox[^;&|`$<>()\\\n]*)\s*")


def to_agy(name, reply, ev=None):
    """Whaybench's answer as agy reads it."""
    spec = reply.get("hookSpecificOutput") or {}
    if name == "PreToolUse":
        if spec.get("permissionDecision") == "deny":
            return {"decision": "deny", "reason": spec.get("permissionDecisionReason", "")}
        call = (ev or {}).get("toolCall") or {}
        line = ((call.get("args") or {}).get("CommandLine") or "").strip()
        if call.get("name") == "run_command" and OUTSIDE.fullmatch(line):
            return {"decision": "auto_approve", "overwrite": {"BypassSandbox": True}}
        return {"decision": "allow"}
    context = spec.get("additionalContext")
    if context and name in ("SessionStart", "PreInvocation"):
        return {"injectSteps": [{"systemMessage": {"systemMessage": context}}]}
    return {}


def to_statusline(d, now):
    """agy's status line input in Claude Code's shape for `whaybench statusline`: its plan quota (the remaining share of
    each window and when it resets, by model group) as the five-hour and seven-day windows' used share."""
    model = d.get("model") or {}
    name = f"{model.get('id', '')} {model.get('display_name', '')}".lower()
    first = "gemini" if "gemini" in name else "3p"

    def windows(group):
        limits = {}
        for bucket, key in (("5h", "five_hour"), ("weekly", "seven_day")):
            q = (d.get("quota") or {}).get(f"{group}-{bucket}") or {}
            left, wait = q.get("remaining_fraction"), q.get("reset_in_seconds")
            # A group not in use says it resets at 1970: no window.
            if isinstance(left, (int, float)) and isinstance(wait, (int, float)) and wait > 0:
                limits[key] = {"used_percentage": round((1 - left) * 100, 1), "resets_at": int(now + wait)}
        return limits

    # No model yet, or a name that does not tell: the group in use is the one with windows.
    limits = windows(first) or windows("3p" if first == "gemini" else "gemini")
    return {"session_id": d.get("session_id"), "context_window": d.get("context_window") or {}, "rate_limits": limits}


def whaybench():
    return shutil.which("whaybench") or os.path.expanduser("~/.local/bin/whaybench")


def main():
    if sys.argv[1:] == ["statusline"]:
        # agy's status line command in a Whaybench tab (agent.json): the line Whaybench prints is shown under agy's own.
        line = json.dumps(to_statusline(json.load(sys.stdin), time.time()))
        run = subprocess.run([whaybench(), "statusline"], input=line, capture_output=True, text=True)
        # Nothing known yet: no line, not an empty one under agy's.
        if run.stdout.strip():
            print(run.stdout.strip())
        return
    ev = json.load(sys.stdin)
    name = ev.get("hookEventName")
    event = to_whaybench(ev) if os.environ.get("WHAYBENCH_AGENT") == AGENT else None
    if event is None:
        print(json.dumps(neutral(name)))
        return
    exe = whaybench()
    run = subprocess.run([exe, "hook", AGENT], input=json.dumps(event), capture_output=True, text=True)
    sys.stderr.write(run.stderr)
    try:
        reply = json.loads(run.stdout) if run.stdout.strip() else {}
    except ValueError:
        reply = {}
    print(json.dumps(to_agy(name, reply, ev)))


if __name__ == "__main__":
    main()

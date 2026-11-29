# AGENTS.md

## Build and test

    tools/fetch-smithay.sh
    cargo test --workspace
    sh tools/test-install.sh    # the system package part of install.sh, per distribution
    cargo run --release -p whaybench -- --app alacritty

After changing `mod/context-map` or the hook and MCP code (`crates/wb-core/src/hook.rs`, `map_tool.rs`,
`crates/whaybench/src/mcp.rs`), run `claude plugin validate mod/context-map`, build the release binary (the plugin
calls `~/.local/bin/whaybench`), and run one short session with a temporary data folder that uses the map tool:

    d=$(mktemp -d); WHAYBENCH_DATA_DIR=$d WHAYBENCH_TAB=t1 claude -p "Add a topic 'test' with the context_map tool." \
      --allowedTools=mcp__plugin_context-map_whaybench__context_map && ls $d/sessions && cat $d/*-*.json

## Rules

- Whaybench runs as a normal user. Do not require root or sudo.
- User data lives in one directory: `~/.local/share/whaybench` by default,
  `--data-dir` to change it. No fixed paths in code. Paths stored in files
  are relative to that directory.
- Only `whaybench map` writes map files. Only `whaybench record` and
  `whaybench hook <agent>` write session records, states and answers.
  `mod/context-map` is the Claude Code connector and calls these commands.
- Internal values (setting keys, stored values, states, log messages) are in
  English.
- Text shown on screen goes in Fluent files: `config/lang/en.ftl`, and
  `addons/languages/<lang>/messages.ftl` with the same keys in the same order
  (`i18n::t`, `i18n::f`).
- Text only the agent reads (requests, worker prompts, Codex context) is
  English in every language: `config/lang/ai.ftl` (`i18n::ai`, `i18n::ai_f`).
  It is never translated.
- Code holds only the default theme and map style. Others are add-on folders
  under `addons/`.
- Apps inside panels cannot move or resize their panel: Whaybench ignores
  those requests and draws the title bar itself. A panel moves by its title
  bar and is resized by its borders.

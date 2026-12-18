# hey

A terminal agent that runs on your laptop or your own server.

Ask a question, hand it a repo, or pipe a reply into a script. In an interactive session,
replies and tool output stream into your scrollback, and you can keep typing while hey works.

[Install](#install) · [User guide](GUIDE.md) · [Configuration](defaults.toml) · [Changelog](CHANGELOG.md)

![hey streaming a reply in a terminal](hey_demo.gif)

## Install

```sh
cargo install hey-rs
```

Set `OPENAI_API_KEY` and run `hey`, or sign in with `hey --login copilot` and pick a model
with `/model`. Hey also works with Anthropic, Gemini, OpenRouter, and local models through Ollama.

## Try it

```sh
hey                               # open an interactive session
hey 'Where are the tests?'        # ask once and exit
hey -r 'Run them'                 # continue the most recent conversation
hey --plan 'Refactor the parser'  # plan before editing
hey -P 'Summarize @CHANGELOG.md'  # print only the reply
```

- **Work in a repo.** Attach files with `@`, set permissions per tool, and review a plan before
  allowing edits. Use `/undo` to restore checkpointed file changes.
- **Keep a conversation going.** Open saved threads with `/threads`, or press Ctrl+X to see what
  the agent read, changed, and ran. Queue a follow-up or steer the current reply as it streams.
- **Pick up somewhere else.** Run `hey --serve` on a machine you own. Close your terminal and
  reconnect from another one while the answer is still running.

## More

- [Self-hosting](GUIDE.md#remote-hosting) · [Desktop](desktop/README.md) · [Android](android/README.md)
- [MCP servers](GUIDE.md#mcp-servers) · [Agent Skills](GUIDE.md#skills) · [Editor integration](GUIDE.md#editor-integration)

[MIT](LICENSE)

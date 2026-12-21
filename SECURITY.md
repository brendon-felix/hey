# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately, through GitHub's
[private vulnerability reporting](https://github.com/brendon-felix/hey/security/advisories/new),
not in a public issue. Expect a first answer within a week.

## Supported versions

Only the latest release receives fixes.

## Threat model

`hey` runs tools (files, shell, MCP servers) at a model's request, so its trust
boundaries are these:

- **The model is not trusted.** Every tool call is subject to its permission
  (`allow`, `confirm`, `deny`) in `[tools.permissions]`. `allow_all`, `allow`ed
  shell and hooks remove that protection; `shell` commands are not confined
  to a directory.
- **Whoever holds the host's token can run its tools.** `hey --serve` has one
  shared bearer token (compared in constant time) and no TLS. Listen on
  127.0.0.1 or a private network (Tailscale, WireGuard, SSH tunnel), or put an
  HTTPS reverse proxy in front. Do not expose the port to the internet.
- **Allowlisted WorkOS users are host operators.** When `[server.workos]` is
  enabled behind an HTTPS reverse proxy, each approved WorkOS subject gets the
  same host API access as a holder of the shared bearer. This is not a private
  workspace or a restricted role. Use separate WorkOS application client IDs
  for hosts that must not accept one another’s credentials.
- **A client's machine is protected by its own rules.** When the host calls
  tools on a client, the client checks `[machines.NAME]` `allow` and
  `exclude` before touching a directory, and asks otherwise.
- **The config is trusted.** Hooks and MCP servers in `hey.toml` run arbitrary
  commands as you.
- **Fetched pages, files and MCP results are untrusted input** to the model
  and can attempt prompt injection. Keep `confirm` on tools that change things
  when reading content you do not trust.

Logs never include prompts or replies unless `[log] content = true`.

# Machine runners

A machine runner lets an agent on a hosted `hey` server read text files or, when explicitly enabled,
run commands on a named machine, even when no interactive client from that machine is in the conversation. The runner is a separate
macOS or Linux process. It polls the host for work; it does not join, follow, or share a conversation
and does not need the host's conversation token or model credentials. The file contents it returns
are visible to the requesting agent as tool output.

The broker is off unless the host starts with `--runner-registry`. By default, the only tool is
`runner_read`, which takes an enrolled runner name and a path relative to that runner's configured
root, for example `{"runner":"build-mac","path":"reports/summary.txt"}`. It asks for approval by
default, independently of the ordinary `read` permission. A read is limited to 32 KiB of UTF-8 from
a regular file. Absolute paths, dot-prefixed path components (including `.` and `..`), symlinks, and
hard-linked files are rejected. Use a dedicated root containing only files you intend to share, not
your home directory or a workspace with secrets. A runner that isn't polling (for example, because
the machine is asleep) returns an unavailable error rather than queueing work for later.

Windows runners and standalone local-agent controllers are not supported: the controller must
be a `hey --serve` host with the runner broker enabled.

## Enroll one runner

1. Generate a fresh random 32-byte token, encoded as 64 hex characters (for example with
   `openssl rand -hex 32`, directed into a private file). Use a different token for each runner,
   never the conversation server token. Install matching token files on the host and runner over
   a secure channel. Keep the token out of TOML, command arguments, and logs. The runner's file
   must be a private regular file owned by the account running it (`chmod 600`), separate from
   the config and outside the read root. Keep the host copy private and readable by `hey --serve`.
2. On the host, create a TOML registry such as `/etc/hey/runners.toml`. Use the same name on
   both sides (1–63 lowercase ASCII letters, digits, or hyphens). The host token path must be
   absolute:

   ```toml
   [build-mac]
   token_file = "/etc/hey/runner-tokens/build-mac"
   ```

   Start the served host with the registry:

   ```sh
   hey --serve --runner-registry /etc/hey/runners.toml
   ```

   This adds a separate plain-HTTP listener on **`127.0.0.1:7701` only**, regardless of the
   conversation server's `[server] listen` setting. The runner routes and credentials are separate
   from the conversation API. The registry is read at host startup; restart the host to add or
   change entries.
3. For a runner on another machine, have the administrator terminate TLS at an HTTPS reverse proxy
   on the broker host and forward only `GET /v1/machine-runner/<name>/next` and
   `POST /v1/machine-runner/<name>/report` to `http://127.0.0.1:7701`. Preserve the method, path,
   body, and `Authorization` header. Do not cache these routes or log credentials or file bodies;
   allow more than 20 seconds for the long poll. Do not publish port 7701 directly or forward
   runner requests to the conversation listener. The runner accepts plain HTTP only for a
   loopback URL (for example, `http://127.0.0.1:7701` for a test on the broker host).
4. On the runner, create a local TOML config, such as `~/.config/hey/runner.toml`. Use the proxy's
   HTTPS base URL, not a full endpoint path. Replace the sample paths with paths on that machine:

   ```toml
   url = "https://runners.example.com"
   name = "build-mac"
   token_file = "/Users/alex/.config/hey/runner.token"
   root = "/Users/alex/Shared/hey-readonly"
   ```

   Test in the foreground with `hey --machine-runner "$HOME/.config/hey/runner.toml"`.
   In a conversation on the enrolled host, ask the agent to read a known, non-sensitive file using
   `runner_read` and approve the call.

## Enable non-interactive commands (optional)

Upgrade both binaries, then set `allow_exec = true` in the runner's section of the **host
registry** and at the top level of the **runner's local config**. Restart both processes. For
HTTPS proxies, also preserve the `X-Hey-Runner-Exec` request header. Existing enrollments remain
read-only by default; older runners can still read but cannot receive commands.

`runner_exec` has its own confirmation rule and is unavailable in plan mode. For example:

```json
{"runner":"build-mac","command":"hostname; pwd","timeout_secs":10}
```

This runs `/bin/sh -c` without stdin, starting in the configured root. It returns an exit
status and bounded output (up to 32 KiB including status). The timeout defaults to 30 seconds
and accepts 1–120 seconds. Jobs are not queued or replayed. A lost response does not imply the
command didn't run. This is not an interactive login or persistent background-process manager.

**The root is a working directory, not a sandbox.** Commands can read and write anything the
runner account can access and can use its network. A timeout is not a security boundary: processes
that leave the original process group can survive it. Only enable this for a trusted host and use a
dedicated, least-privilege OS account where possible. Don't run the runner as root.

## Run at login

These examples start the runner as an ordinary user, not as root. Change the binary and config
paths for your installation. They don't automatically restart after an authentication rejection.
Neither example keeps a sleeping machine available.

### macOS: launchd LaunchAgent

Save as `~/Library/LaunchAgents/com.example.hey-machine-runner.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.example.hey-machine-runner</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/alex/.local/bin/hey</string>
        <string>--machine-runner</string>
        <string>/Users/alex/.config/hey/runner.toml</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
```

Load it from that user's login session:

```sh
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.example.hey-machine-runner.plist"
```

Stop and unload it with `launchctl bootout "gui/$(id -u)/com.example.hey-machine-runner"`; rerun
`bootstrap` to start it again.

### Linux: systemd user unit

Save as `~/.config/systemd/user/hey-machine-runner.service`:

```ini
[Unit]
Description=hey machine runner

[Service]
ExecStart=%h/.local/bin/hey --machine-runner %h/.config/hey/runner.toml

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now hey-machine-runner.service
```

Use `systemctl --user stop hey-machine-runner.service` to stop it, or `disable --now` to also
remove it from future logins. Use `start` to restart a stopped, enabled unit.

## Revoke or rotate

To revoke a runner, remove **its token file on the broker host**. The broker checks that file on
each authenticated request and again before handing a job to an outstanding poll. No host restart
is needed to invalidate the token. This cannot recall a job already delivered or data already
returned; stop the runner process as well if you control it.

To rotate, stop the runner, replace both token files with a fresh matching token, restart the
broker, and start the runner again. Both pin the credential at startup. Removing only the local
copy will not revoke a running client or invalidate a copied credential. Use a local filesystem;
a stalled filesystem read can outlive the host's deadline.

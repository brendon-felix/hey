//! Submit a notification to the desktop session on the machine running hey.

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use {
    anyhow::{Context, bail, ensure},
    std::{process::Stdio, time::Duration},
    tokio::process::Command,
};

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub async fn send(title: &str, body: &str) -> anyhow::Result<()> {
    ensure!(
        !title.contains('\0') && !body.contains('\0'),
        "desktop notification text cannot contain NUL characters"
    );
    let mut command = notification_command(title, body)?;
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .with_context(|| format!("desktop notification helper {program} timed out"))?
        .with_context(|| format!("could not run desktop notification helper {program}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            bail!(
                "desktop notification helper {program} failed ({})",
                output.status
            );
        }
        bail!(
            "desktop notification helper {program} failed ({}): {detail}",
            output.status
        );
    }
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub async fn send(_title: &str, _body: &str) -> anyhow::Result<()> {
    anyhow::bail!("desktop notifications are not supported on this platform")
}

#[cfg(target_os = "windows")]
fn notification_command(title: &str, body: &str) -> anyhow::Result<Command> {
    // Use the built-in Windows PowerShell Start-menu identity rather than an
    // unregistered hey AUMID. Windows will attribute the toast to PowerShell.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$manager = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime]
$template = [Windows.UI.Notifications.ToastTemplateType, Windows.UI.Notifications, ContentType=WindowsRuntime]::ToastText02
$xml = $manager::GetTemplateContent($template)
$text = $xml.GetElementsByTagName('text')
$null = $text.Item(0).AppendChild($xml.CreateTextNode([string]$env:HEY_TOAST_TITLE))
$null = $text.Item(1).AppendChild($xml.CreateTextNode([string]$env:HEY_TOAST_BODY))
$toast = [Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications, ContentType=WindowsRuntime]::new($xml)
$notifier = $manager::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe')
if ($notifier.Setting -ne 'Enabled') { throw ('Windows toast notifications are unavailable: ' + $notifier.Setting) }
$notifier.Show($toast)
"#;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system_root = std::env::var_os("SystemRoot").context("Windows SystemRoot is not set")?;
    let powershell = std::path::PathBuf::from(system_root)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(powershell);
    // Metadata is never part of PowerShell syntax or parsed as XML markup.
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            SCRIPT,
        ])
        .env("HEY_TOAST_TITLE", title)
        .env("HEY_TOAST_BODY", body);
    Ok(command)
}

#[cfg(target_os = "macos")]
fn notification_command(title: &str, body: &str) -> anyhow::Result<Command> {
    let mut command = Command::new("/usr/bin/osascript");
    command.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        "--",
        title,
        body,
    ]);
    Ok(command)
}

#[cfg(target_os = "linux")]
fn notification_command(title: &str, body: &str) -> anyhow::Result<Command> {
    // Freedesktop notification bodies may be rendered as markup.
    let body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut command = Command::new("notify-send");
    command.args(["--app-name=hey", "--", title, &body]);
    Ok(command)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_literal_and_cannot_supply_notify_send_options() {
        let title = "--help";
        let command = notification_command(title, "'\"; $HOME <b>&</b> 第二行").unwrap();
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            [
                "--app-name=hey",
                "--",
                title,
                "'\"; $HOME &lt;b&gt;&amp;&lt;/b&gt; 第二行",
            ]
        );
    }
}

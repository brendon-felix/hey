# Build and install Hey Desktop for the machine running Nushell.
const DESKTOP_DIR = path self desktop

def --wrapped checked [command: string, ...args: string] {
    ^$command ...$args
    if $env.LAST_EXIT_CODE != 0 {
        error make {msg: $'($command) failed with exit code ($env.LAST_EXIT_CODE).'}
    }
}

def main [
    --bundle-only  # Build without installing
    --offline      # Use installed npm dependencies and cached Cargo crates
    --open         # Launch Hey after installing (macOS only)
] {
    let os = $nu.os-info.name
    if $os not-in [macos windows linux] {
        error make {msg: $'Unsupported platform: ($os).'}
    }
    if $open and ($os != 'macos' or $bundle_only) {
        error make {msg: '--open requires a macOS installation.'}
    }
    cd $DESKTOP_DIR
    if $offline {
        $env.CARGO_NET_OFFLINE = 'true'
        if not ('node_modules' | path exists) {
            error make {msg: 'node_modules is missing; run without --offline first.'}
        }
    } else {
        checked npm ci
    }
    let metadata = (^cargo metadata --format-version 1 --no-deps --locked --manifest-path src-tauri/Cargo.toml | from json)
    let release = ($metadata.target_directory | path join release)
    let version = (open package.json).version
    match $os {
        macos => {
            if not $bundle_only and (ps | where name == 'hey-desktop' | is-not-empty) {
                error make {msg: 'Quit Hey Desktop before reinstalling it.'}
            }
            with-env {APPLE_SIGNING_IDENTITY: '-'} {
                checked npm run tauri -- build --bundles app -- --locked
            }
            let app = ($release | path join bundle macos Hey.app)
            checked codesign --verify --deep --strict $app
            if $bundle_only {
                print $app
                return
            }
            let dir = ($nu.home-dir | path join Applications)
            let destination = ($dir | path join Hey.app)
            mkdir $dir
            let staging = (^mktemp -d ($dir | path join '.hey-install.XXXXXX') | str trim)
            let staged = ($staging | path join Hey.app)
            let backup = ($staging | path join previous.app)
            checked ditto $app $staged
            checked codesign --verify --deep --strict $staged
            if ($destination | path exists) { mv $destination $backup }
            try {
                mv $staged $destination
            } catch {|err|
                if ($backup | path exists) { mv $backup $destination }
                error make {msg: $err.msg}
            }
            rm --recursive $staging
            print $'Installed ($destination)'
            if $open { checked open $destination }
        }
        windows => {
            checked npm run tauri -- build --bundles nsis -- --locked
            let bundles = ($release | path join bundle nsis)
            # Keep the native directory path out of Nu's glob syntax: on
            # Windows the backslashes in an absolute path are parsed as escapes.
            let artifacts = (do {
                cd $bundles
                glob 'Hey_*-setup.exe' | where {|artifact|
                    $artifact | path basename | str starts-with $'Hey_($version)_'
                }
            })
            if ($artifacts | length) != 1 {
                error make {msg: $'Expected one Hey ($version) NSIS installer in ($bundles).'}
            }
            let artifact = ($artifacts | first)
            if $bundle_only {
                print $artifact
                return
            }
            if (ps | where name =~ '(?i)^hey-desktop(\.exe)?$' | is-not-empty) {
                error make {msg: 'Quit Hey Desktop before reinstalling it.'}
            }
            # PowerShell explicitly waits for the GUI installer, propagating its result.
            with-env {HEY_DESKTOP_SETUP: $artifact} {
                checked powershell.exe -NoProfile -NonInteractive -Command '$p = Start-Process -FilePath $env:HEY_DESKTOP_SETUP -ArgumentList /S -PassThru -Wait; exit $p.ExitCode'
            }
            print 'Installed Hey for the current user. Open Hey from the Start menu.'
        }
        linux => {
            checked npm run tauri -- build --no-bundle -- --locked
            let executable = ($release | path join hey-desktop)
            if $bundle_only {
                print $executable
                return
            }
            let dir = ($nu.home-dir | path join .local bin)
            mkdir $dir
            let destination = ($dir | path join hey-desktop)
            checked install -m 755 $executable $destination
            print $'Installed ($destination)'
        }
    }
}

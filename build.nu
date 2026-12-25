# Build the hey CLI into target/release, on fermi when fermi-build is available.
def main [
    --local # Compile on this machine
] {
    cd $env.FILE_PWD
    if not $local and $nu.os-info.name == 'macos' and $nu.os-info.arch == 'aarch64' and (which fermi-build | is-not-empty) {
        let target = 'aarch64-apple-darwin'
        ^fermi-build --mac --get $'($target)/release/hey=target/release/hey' -- cargo zigbuild --release --locked --target $target
    } else {
        ^cargo build --release
    }
}

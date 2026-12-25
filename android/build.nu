#!/usr/bin/env nu

# Build the Android app, on fermi when fermi-build is available, and collect its APKs in
# app/build/outputs/apk. Extra arguments go to Gradle, such as -Psubroutine.offlineOnly=true.
def --wrapped main [
    --release # Build the unsigned release APK instead of the debug one
    --local # Build here even if fermi-build is available
    ...args: string
] {
    cd $env.FILE_PWD
    let variant = if $release { 'release' } else { 'debug' }
    let task = if $release { ':app:assembleRelease' } else { ':app:assembleDebug' }
    let gradle = [sh ./gradlew --no-daemon --console=plain $task ...$args]
    if $local or $nu.os-info.name != 'macos' or (which fermi-build | is-empty) {
        ^sh ./gradlew --no-daemon $task ...$args
        if $env.LAST_EXIT_CODE != 0 { error make {msg: 'Gradle build failed'} }
        return
    }
    let name = if $release { 'app-release-unsigned.apk' } else { 'app-debug.apk' }
    let apk = $'app/build/outputs/apk/($variant)/($name)'
    # Git ignores this file, but the build reads it when present.
    let services = 'app/google-services.json'
    let include = if ($services | path exists) { [--include $'android/($services)'] } else { [] }
    let command = ['ANDROID_HOME="$HOME/Android/Sdk" JAVA_HOME=/usr/lib/jvm/java exec "$@"']
    ^fermi-build --root .. --dir android --keep android/.gradle --keep android/build --keep android/app/build ...$include --get $'src:android/($apk)=($apk)' -- sh -c ...$command sh ...$gradle
    if $env.LAST_EXIT_CODE != 0 { error make {msg: 'Gradle build failed on fermi'} }
    if not $release {
        # Keep this machine's debug key, so the APK still updates installs made from here.
        let keystore = ('~/.android/debug.keystore' | path expand)
        let sdk = ($env.ANDROID_HOME? | default ('~/Library/Android/sdk' | path expand))
        let signers = (glob $'($sdk)/build-tools/*/apksigner' | sort --natural)
        if ($keystore | path exists) and ($signers | is-not-empty) {
            # apksigner needs Java, which Android Studio bundles.
            let studio = '/Applications/Android Studio.app/Contents/jbr/Contents/Home'
            if 'JAVA_HOME' not-in $env and ($studio | path exists) { $env.JAVA_HOME = $studio }
            ^($signers | last) sign --ks $keystore --ks-pass pass:android --ks-key-alias androiddebugkey $apk
            if $env.LAST_EXIT_CODE != 0 { error make {msg: 'Could not re-sign the debug APK'} }
        }
    }
    print ($apk | path expand)
}

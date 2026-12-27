# Builds the release files of Windows x64 into dist\, as scripts/package.sh does those of macOS. The
# release signs both together. dist\commit names the source.
# With -Install it then installs them as your own build, in place of the sw8shop of this user.
param([switch] $Install)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-Location "$PSScriptRoot\.."
$root = (Get-Location).Path
function Field($name, $file) {
    (Select-String -Path $file -Pattern "^$name = `"(.*)`"" | Select-Object -First 1).Matches.Groups[1].Value
}
function Run {
    & $args[0] $args[1..($args.Count - 1)]
    if ($LASTEXITCODE) { throw "$($args -join ' ') failed" }
}
$version = Field version Cargo.toml
# The window compares its own version with the daemon's to say when it is out of date.
if ((Field version app\Cargo.toml) -ne $version) { throw "app\Cargo.toml must have version $version" }
$commit = git describe --always --dirty --abbrev=12 "--exclude=*"

Run powershell -NoProfile -ExecutionPolicy Bypass -File scripts\setup.ps1
# No path of this computer in the programs, and no need for the Visual C++ runtime on another one.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$env:USERPROFILE=home", "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$root=sw8shop", '-Ctarget-feature=+crt-static'
) -join [char]0x1f
$env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
Run cargo build --release --locked -p sw8shop
Run cargo build --release --locked --manifest-path app\Cargo.toml
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$appTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'app\target' }

$work = Join-Path ([IO.Path]::GetTempPath()) ('sw8-package-' + [guid]::NewGuid())
# On the volume of dist\, so that it moves there by a rename.
$out = Join-Path $root ('.dist-' + [guid]::NewGuid())
New-Item -ItemType Directory $work, $out | Out-Null
try {
    # The console that the terminals use ships beside sw8shop.exe, with Microsoft's MIT notice.
    Copy-Item "$target\release\sw8shop.exe", "$appTarget\release\sw8-app.exe", .tools\conpty\conpty.dll, `
        .tools\conpty\OpenConsole.exe, packaging\conpty-LICENSE.txt $work
    Copy-Item packaging\uninstall.ps1 "$work\sw8shop-uninstall.ps1"
    Run cargo run -q --release --locked -p sw8-notices "--" "$work\sw8shop-LICENSES.txt" x86_64-pc-windows-msvc app crates\sw8shop
    foreach ($program in 'sw8shop.exe', 'sw8-app.exe') {
        # One character for each byte.
        $text = [IO.File]::ReadAllText("$work\$program", [Text.Encoding]::GetEncoding(28591))
        foreach ($local in $env:USERPROFILE, $root, $cargoHome) {
            # C and C++ code can write paths with a slash.
            foreach ($form in $local, $local.Replace('\', '/')) {
                if ($text.Contains($form)) { throw "$program contains $form" }
            }
        }
    }
    # Without the name of the user who builds it.
    Run "$env:SystemRoot\System32\tar.exe" -czf "$out\sw8shop-$version-windows-x64.tar.gz" --numeric-owner --uid 0 --gid 0 -C $work `
        sw8shop.exe sw8-app.exe conpty.dll OpenConsole.exe conpty-LICENSE.txt sw8shop-LICENSES.txt sw8shop-uninstall.ps1
    Set-Content "$out\commit" $commit -Encoding Ascii
    Remove-Item -Recurse -Force dist -ErrorAction SilentlyContinue
    Move-Item $out dist
    Get-ChildItem dist
} finally {
    Remove-Item -Recurse -Force $work, $out -ErrorAction SilentlyContinue
}

if ($Install) {
    # Beside its place, so that each file moves there by a rename.
    $new = "$env:USERPROFILE\.local\bin\.sw8shop-$([guid]::NewGuid())"
    New-Item -ItemType Directory -Force $new | Out-Null
    Run "$env:SystemRoot\System32\tar.exe" -xzf "dist\sw8shop-$version-windows-x64.tar.gz" -C $new
    Run "$new\sw8shop.exe" install $new
    "Installed your own build of sw8shop $version"
}

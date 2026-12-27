# Tests the public installer of Windows, `sw8shop install` and the uninstaller with this build, a private
# user folder and a key that exists only here. It leaves out the entries of the real user, see the marker in
# bootstrap.ps1. Run it on Windows after `cargo build -p sw8shop`.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$here = $PSScriptRoot
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$here\..\target" }
$new = "$target\debug\sw8shop.exe"
if (-not (Test-Path $new)) { throw 'build sw8shop first: cargo build -p sw8shop' }
$t = Join-Path ([IO.Path]::GetTempPath()) ('sw8-' + [guid]::NewGuid().ToString().Substring(0, 8))
$feed = "$t\feed"
$release = "$t\release"
New-Item -ItemType Directory $feed, $release, "$t\user" | Out-Null
$saved = $env:USERPROFILE, $env:SW8SHOP_HOME, $env:SW8SHOP_DISCOVERY
$env:USERPROFILE = "$t\user"
$env:SW8SHOP_HOME = "$t\user\.sw8shop"
$env:SW8SHOP_DISCOVERY = 'off'
Remove-Item Env:SSH_CONNECTION, Env:SW8SHOP_TERMINAL -ErrorAction SilentlyContinue
$bin = "$t\user\.local\bin"
$cli = "$bin\sw8shop.exe"
$keygen = "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe"
function Fail($why) { throw "FAILED: $why" }
# Windows PowerShell makes a program's stderr an error, which 'Stop' would throw.
function Quiet { $ErrorActionPreference = 'Continue'; & $args[0] $args[1..($args.Count - 1)] *> $null; -not $LASTEXITCODE }

# release <marker>: this build, with a cmd.exe as the window and a file that tells this release apart.
function Release($marker) {
    Remove-Item "$release\*", "$feed\*" -Force
    Copy-Item $new "$release\sw8shop.exe"
    Copy-Item "$env:SystemRoot\System32\cmd.exe" "$release\sw8-app.exe"
    Copy-Item "$here\uninstall.ps1" "$release\sw8shop-uninstall.ps1"
    Set-Content "$release\$marker" $marker
    & "$env:SystemRoot\System32\tar.exe" -czf "$feed\sw8shop-1.0.0-windows-x64.tar.gz" -C $release @((Get-ChildItem $release).Name)
    Release-Sums
}
function Release-Sums {
    Set-Content "$feed\release.json" '{"version":"1.0.0"}' -Encoding Ascii -NoNewline
    Remove-Item "$feed\SHA256SUMS*" -ErrorAction SilentlyContinue
    $sums = Get-ChildItem $feed | ForEach-Object { "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)" }
    [IO.File]::WriteAllText("$feed\SHA256SUMS", ($sums -join "`n") + "`n")
    & $keygen -q -Y sign -f "$t\key" -n sw8shop-release "$feed\SHA256SUMS" 2> $null
}
# The public installer from the feed, without the entries of the real user. Its output goes to $t\log.
function Install {
    $text = (Get-Content "$here\bootstrap.ps1" -Raw).Replace('@KEYS@', "sw8shop $(Get-Content "$t\key.pub")")
    $text = $text.Replace('https://sw8shop.com/updates/stable', "file:///$($feed.Replace('\', '/'))").Replace('=https', '=file')
    $text = $text.Substring(0, $text.IndexOf('# The entries of this user')) + '}'
    Invoke-Expression $text *> "$t\log"
}
# @(): one line would be a string, and [-1] its last letter.
function Last { @(Get-Content "$t\log" | Where-Object { $_ })[-1] }

try {
    & $keygen -q -t ed25519 -N '""' -f "$t\key" 2> $null
    if (-not (Test-Path "$t\key")) { & $keygen -q -t ed25519 -N "" -f "$t\key" }
    $version = (& $new --version)

    Release first
    Install
    if ((Last) -ne "installed $version") { Get-Content "$t\log"; Fail 'first install' }
    if (Quiet $cli daemon status) { Fail 'it started a daemon' }
    Install
    if ((Last) -ne "installed $version") { Get-Content "$t\log"; Fail 'second install' }
    # A changed file changes nothing.
    Add-Content "$feed\release.json" ' '
    Install
    if ((Last) -notlike 'sw8shop: release.json is not the signed file') { Get-Content "$t\log"; Fail 'a changed file' }

    # Over a running daemon and a running window, which keeps its file.
    Release second
    if (-not (Quiet $cli project ls)) { Fail 'the daemon does not start' }
    $window = Start-Process "$bin\sw8-app.exe" -ArgumentList '/c', 'ping -n 60 127.0.0.1 >nul' -WindowStyle Hidden -PassThru
    Install
    if ((Last) -ne "installed $version") { Get-Content "$t\log"; Fail 'an install over a running daemon' }
    # A file that the new release lacks stays: the install cannot tell it from one of the user, such as claude.exe.
    if (-not (Test-Path "$bin\second")) { Fail 'the files of the new release' }
    if (-not (Quiet $cli daemon status)) { Fail 'the new daemon does not run' }
    Stop-Process -Id $window.Id
    $window.WaitForExit()

    # When a file cannot move, the earlier ones come back with their daemon. A folder with an open file in it
    # does not move, and its name comes last.
    Release third
    Set-Content "$release\zz" zz
    & "$env:SystemRoot\System32\tar.exe" -czf "$feed\sw8shop-1.0.0-windows-x64.tar.gz" -C $release @((Get-ChildItem $release).Name)
    Release-Sums
    New-Item -ItemType Directory "$bin\zz" | Out-Null
    $held = [IO.File]::Open("$bin\zz\held", 'Create')
    Install
    $held.Close()
    Remove-Item -Recurse "$bin\zz"
    if ((Last) -notlike 'sw8shop: *') { Get-Content "$t\log"; Fail 'a file that cannot move' }
    if ((Test-Path "$bin\third") -or -not (Test-Path "$bin\second")) { Fail 'the earlier files after a rollback' }
    if (-not (Quiet $cli daemon status)) { Fail 'the earlier daemon does not run after a rollback' }

    & { $ErrorActionPreference = 'Continue'; & powershell -NoProfile -ExecutionPolicy Bypass -File "$bin\sw8shop-uninstall.ps1" *> "$t\log" }
    # The markers of the releases stay, as files of the user would.
    $left = @(Get-ChildItem -Force $bin | Where-Object { $_.Name -notin 'first', 'second' })
    if ($left) { Get-Content "$t\log"; Fail "uninstall left $($left.Name -join ', ')" }
    'installer: ok'
} finally {
    if (Test-Path $cli) { Quiet $cli daemon stop | Out-Null }
    $env:USERPROFILE, $env:SW8SHOP_HOME, $env:SW8SHOP_DISCOVERY = $saved
    Remove-Item -Recurse -Force $t -ErrorAction SilentlyContinue
}

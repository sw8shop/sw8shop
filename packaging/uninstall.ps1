# Removes sw8shop of this user: its programs, the Start menu entry, the start at login, the entry in Installed
# apps and, when nothing else is there, %USERPROFILE%\.local\bin in the PATH. The data in
# %USERPROFILE%\.sw8shop stays. Installed apps runs it as sw8shop-uninstall.ps1 beside sw8shop.exe.
$bin = $PSScriptRoot
& "$bin\sw8shop.exe" daemon stop *> $null
$left = @()
foreach ($name in 'sw8shop.exe', 'sw8-app.exe', 'conpty.dll', 'OpenConsole.exe', 'conpty-LICENSE.txt', 'sw8shop-LICENSES.txt', 'sw8shop-uninstall.ps1') {
    $file = Join-Path $bin $name
    Remove-Item -Force $file -ErrorAction SilentlyContinue
    if (Test-Path $file) { $left += $name }
}
Get-ChildItem -Force -Directory $bin -Filter '.sw8shop-*' | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
if ($left) {
    "Close the sw8shop window and remove sw8shop again. These still run: $($left -join ', ')"
    return
}
# The entries of another install stay, such as the user's own while packaging/test.ps1 runs.
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\sw8shop'
$icon = (Get-ItemProperty $entry -ErrorAction SilentlyContinue).DisplayIcon
if ($icon -and [IO.Path]::GetFullPath($icon) -eq [IO.Path]::GetFullPath("$bin\sw8-app.exe")) {
    # The second one is of the notifications, see app/src/win.rs.
    Remove-Item -Recurse -Force $entry, 'HKCU:\Software\Classes\AppUserModelId\sw8shop' -ErrorAction SilentlyContinue
    # The start at login, see crates/platform/src/windows.rs.
    Remove-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' sw8shop -ErrorAction SilentlyContinue
    # Empty when the user has no Start menu folder.
    $programs = [Environment]::GetFolderPath('Programs')
    if ($programs) { Remove-Item -Force (Join-Path $programs sw8shop.lnk) -ErrorAction SilentlyContinue }
}
if (-not (Get-ChildItem -Force $bin)) {
    Remove-Item $bin
    $path = [Environment]::GetEnvironmentVariable('Path', 'User') -split ';'
    if ($path -contains $bin) {
        [Environment]::SetEnvironmentVariable('Path', (($path | Where-Object { $_ -and $_ -ne $bin }) -join ';'), 'User')
    }
}
"removed sw8shop. Its data stays in $env:USERPROFILE\.sw8shop"

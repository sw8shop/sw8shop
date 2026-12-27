# Installs into .tools\ the pinned Zig that builds Ghostty VT, the console that the terminals use, and CMake,
# Ninja, libclang and a part of the Vulkan SDK, which build the speech model's program in the Dictation addon, and
# the source of its voice (no global install). On macOS, setup.sh does this.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-Location "$PSScriptRoot\.."
New-Item -ItemType Directory -Force .tools | Out-Null

# Downloads and unpacks an archive into .tools\<name>.new.
function Get-Tool($name, $url, $hash) {
    Remove-Item -Recurse -Force ".tools\$name.new", ".tools\$name.zip" -ErrorAction SilentlyContinue
    Invoke-WebRequest -UseBasicParsing $url -OutFile ".tools\$name.zip"
    $got = (Get-FileHash ".tools\$name.zip").Hash
    if ($got -ne $hash) { throw "$url has the checksum $got" }
    Expand-Archive ".tools\$name.zip" ".tools\$name.new"
    Remove-Item ".tools\$name.zip"
}

$zig = '0.17.0'
if (-not (Test-Path .tools\zig\zig.exe) -or (& .tools\zig\zig.exe version) -ne $zig) {
    Get-Tool zig "https://ziglang.org/download/$zig/zig-x86_64-windows-$zig.zip" `
        'b5663f69581dcf391293fbf16c06cb80d81d806545ce618b4d0bab7f0eb8c428'
    if (Test-Path .tools\zig) { Remove-Item -Recurse -Force .tools\zig }
    Move-Item ".tools\zig.new\zig-x86_64-windows-$zig" .tools\zig
    Remove-Item .tools\zig.new
}
"zig $zig ready"

$conpty = '1.25.261109001'
if (-not (Test-Path .tools\conpty\$conpty)) {
    Get-Tool conpty "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/$conpty/microsoft.windows.console.conpty.$conpty.nupkg" `
        '3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09'
    New-Item -ItemType Directory -Force .tools\conpty | Out-Null
    Copy-Item .tools\conpty.new\runtimes\win-x64\native\conpty.dll, .tools\conpty.new\build\native\runtimes\x64\OpenConsole.exe .tools\conpty
    New-Item .tools\conpty\$conpty | Out-Null
    Remove-Item -Recurse -Force .tools\conpty.new
}
"conpty $conpty ready"

$cmake = '4.5.2'
if (-not (Test-Path .tools\cmake\$cmake)) {
    Get-Tool cmake "https://github.com/Kitware/CMake/releases/download/v$cmake/cmake-$cmake-windows-x86_64.zip" `
        '146cb18047db605762c0ac1297fc52236d6d03ac0b866a40bbd680534d96d01d'
    if (Test-Path .tools\cmake) { Remove-Item -Recurse -Force .tools\cmake }
    Move-Item ".tools\cmake.new\cmake-$cmake-windows-x86_64" .tools\cmake
    New-Item .tools\cmake\$cmake | Out-Null
    Remove-Item .tools\cmake.new
}
"cmake $cmake ready"

$libclang = '18.1.1'
if (-not (Test-Path .tools\libclang\$libclang)) {
    # A Python wheel is a zip. It has the DLL alone.
    Get-Tool libclang "https://files.pythonhosted.org/packages/0b/2d/3f480b1e1d31eb3d6de5e3ef641954e5c67430d5ac93b7fa7e07589576c7/libclang-$libclang-py2.py3-none-win_amd64.whl" `
        '4dd2d3b82fab35e2bf9ca717d7b63ac990a3519c7e312f19fa8e86dcc712f7fb'
    New-Item -ItemType Directory -Force .tools\libclang | Out-Null
    Copy-Item ".tools\libclang.new\libclang-$libclang.data\platlib\clang\native\libclang.dll" .tools\libclang
    New-Item .tools\libclang\$libclang | Out-Null
    Remove-Item -Recurse -Force .tools\libclang.new
}
"libclang $libclang ready"

$ninja = '1.13.2'
if (-not (Test-Path .tools\ninja\$ninja)) {
    Get-Tool ninja "https://github.com/ninja-build/ninja/releases/download/v$ninja/ninja-win.zip" `
        '07fc8261b42b20e71d1720b39068c2e14ffcee6396b76fb7a795fb460b78dc65'
    if (Test-Path .tools\ninja) { Remove-Item -Recurse -Force .tools\ninja }
    Move-Item .tools\ninja.new .tools\ninja
    New-Item .tools\ninja\$ninja | Out-Null
}
"ninja $ninja ready"

# The shader compiler of later ones, such as 1.4.370, refuses the shaders of this whisper.cpp.
$vulkan = '1.4.335.0'
if (-not (Test-Path .tools\vulkan\$vulkan)) {
    Remove-Item -Recurse -Force .tools\vulkan, .tools\vulkan.new, .tools\vulkan.exe -ErrorAction SilentlyContinue
    Invoke-WebRequest -UseBasicParsing "https://sdk.lunarg.com/sdk/download/$vulkan/windows/vulkansdk-windows-X64-$vulkan.exe" -OutFile .tools\vulkan.exe
    $got = (Get-FileHash .tools\vulkan.exe).Hash
    if ($got -ne '15096bafc1488177b094fe5f5c8070e8cb5331d665f6905ebbaa44a75cfa316c') { throw "the Vulkan SDK has the checksum $got" }
    # copy_only: no driver, no registry and no path of the system.
    $run = Start-Process .tools\vulkan.exe -Wait -PassThru -WindowStyle Hidden -ArgumentList '--root', "`"$PWD\.tools\vulkan.new`"",
        '--accept-licenses', '--default-answer', '--confirm-command', 'install', 'copy_only=1'
    if ($run.ExitCode) { throw "the Vulkan SDK ended with $($run.ExitCode)" }
    New-Item -ItemType Directory .tools\vulkan\Bin, .tools\vulkan\Lib | Out-Null
    Copy-Item .tools\vulkan.new\Bin\glslc.exe .tools\vulkan\Bin
    Copy-Item .tools\vulkan.new\Lib\vulkan-1.lib .tools\vulkan\Lib
    Move-Item .tools\vulkan.new\Include .tools\vulkan\Include
    Remove-Item -Recurse -Force .tools\vulkan.new, .tools\vulkan.exe
    New-Item .tools\vulkan\$vulkan | Out-Null
}
"vulkan $vulkan ready"

# The source of the voice for calls, and the headers that its shaders need. A commit names its content, so it needs
# no checksum.
function Get-Source($name, $url, $commit, $modules) {
    if (-not (Test-Path .tools\$name\$commit)) {
        if (Test-Path .tools\$name) { Remove-Item -Recurse -Force .tools\$name }
        git init -q .tools\$name
        git -C .tools\$name -c core.longpaths=true fetch -q --depth 1 $url $commit
        git -C .tools\$name -c core.longpaths=true checkout -q FETCH_HEAD
        if ($modules) { git -C .tools\$name -c core.longpaths=true submodule update -q --init --depth 1 $modules }
        if ($LASTEXITCODE) { throw "git cannot fetch $url" }
        New-Item .tools\$name\$commit | Out-Null
    }
    "$name $commit ready"
}
Get-Source zonos https://github.com/Zyphra/ZONOS3-Mini 77a3bafdeb2eb2b99d1c15d2bf3339b6062bfc74 `
    servers/ggml/ggml, third_party/zyphra-textnorm
Get-Source spirv https://github.com/KhronosGroup/SPIRV-Headers ce4f29cd5a7b810166292fcf2bb0f7fb9918c60e

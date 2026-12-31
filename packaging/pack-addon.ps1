# Builds an official addon on Windows x64 and writes <out folder>\sw8shop-addon-<id>-<version>-windows-x64.tar.gz,
# as pack-addon.sh does on macOS. Prints the entry of the signed list that <sw8shop.exe> makes for it.
#   powershell -File packaging\pack-addon.ps1 <addon folder> <out folder> <sw8shop.exe>
# Only committed package files go in, so no local state does.
param([string] $folder, [string] $out, [string] $cli)
$ErrorActionPreference = 'Stop'
$folder = (Resolve-Path $folder).Path
$out = (Resolve-Path $out).Path
$root = (Resolve-Path (git -C $folder rev-parse --show-toplevel)).Path
# From a subfolder, git archive would take only the paths below it.
$tree = "HEAD:$(git -C $folder rev-parse --show-prefix)package"
$manifest = git -C $root show "$tree/sw8shop-addon.toml"
function Field($name) { ($manifest | Select-String "^$name = `"(.*)`"" | Select-Object -First 1).Matches.Groups[1].Value }
$id = Field id
$version = Field version

# No path of this computer in the program, and no need for the Visual C++ runtime on another one.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$env:USERPROFILE=home", "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$root=sw8shop", '-Ctarget-feature=+crt-static'
) -join [char]0x1f
$env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
# For whisper.cpp in Dictation: the build tools of setup.ps1, and code for every PC and not only
# for this one. The cmake crate drops the /O2 of CMake's own flags, and speech then takes 14 times as long.
$tools = "$(Split-Path $PSScriptRoot)\.tools"
$env:CMAKE = "$tools\cmake\bin\cmake.exe"
$env:LIBCLANG_PATH = "$tools\libclang"
$env:VULKAN_SDK = "$tools\vulkan"
# MSBuild makes paths that are too long for Windows.
$env:CMAKE_GENERATOR = 'Ninja'
$env:PATH = "$tools\ninja;$env:PATH"
$env:GGML_NATIVE = 'OFF'
# CMake's folders below it are deep, and MSVC fails on a path over 260 characters, which a clone in a deep
# folder reaches. Only Dictation has a voice.
if (-not $env:CARGO_TARGET_DIR -and (Test-Path "$folder\voice\CMakeLists.txt")) {
    $env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\sw8t"
}
$env:CMAKE_C_FLAGS_RELEASE = $env:CMAKE_CXX_FLAGS_RELEASE = '/MT /O2 /Ob2 /DNDEBUG'
# Its C and C++ name their source files, which are in the build folder and in Cargo's. cl.exe reads its options from CL too.
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$folder\target" }
$env:CL = "/d1trimfile:$target\ /d1trimfile:$cargoHome\"
$built = & cargo build --release --locked --manifest-path "$folder\Cargo.toml" --message-format=json-render-diagnostics |
    ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq "sw8shop-$id" } |
    ForEach-Object { $_.executable }
if ($LASTEXITCODE -or -not $built) { throw "the crate in $folder has no program sw8shop-$id" }

$work = Join-Path ([IO.Path]::GetTempPath()) ('sw8-addon-' + [guid]::NewGuid())
$package = "$work\sw8shop-addon-$id"
New-Item -ItemType Directory "$package\bin" | Out-Null
try {
    # A file, because PowerShell would change the bytes in a pipe.
    git -C $root archive -o "$work\package.tar" $tree
    if ($LASTEXITCODE) { throw "git archive $tree failed" }
    & "$env:SystemRoot\System32\tar.exe" -xf "$work\package.tar" -C $package
    Copy-Item $built "$package\bin\sw8shop-$id.exe"
    # The voice of Dictation, a program in C++.
    if (Test-Path "$folder\voice\CMakeLists.txt") {
        # Cargo finds the compiler by itself, CMake needs its variables.
        $vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath
        cmd /c "`"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && set" | ForEach-Object {
            if ($_ -match '^([^=]+)=(.*)$') { Set-Item "env:$($matches[1])" $matches[2] }
        }
        $voice = "$target\voice"
        $headers = "$target\spirv"
        & $env:CMAKE -S "$tools\spirv" -B $headers -DCMAKE_INSTALL_PREFIX="$headers\out" -DSPIRV_HEADERS_ENABLE_TESTS=OFF | Out-Host
        & $env:CMAKE --install $headers | Out-Host
        $env:CL = "$env:CL /d1trimfile:$tools\"
        & $env:CMAKE -S "$folder\voice" -B $voice -DCMAKE_BUILD_TYPE=Release "-DZONOS=$($tools.Replace('\', '/'))/zonos" `
            -DGGML_VULKAN=ON "-DCMAKE_PREFIX_PATH=$headers\out" -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded | Out-Host
        & $env:CMAKE --build $voice --target sw8shop-voice | Out-Host
        if ($LASTEXITCODE) { throw 'the voice does not build' }
        Copy-Item "$voice\sw8shop-voice.exe" "$package\bin"
        # Its ONNX Runtime needs them, and not every Windows has them.
        foreach ($name in 'msvcp140', 'msvcp140_1', 'vcruntime140', 'vcruntime140_1') {
            Copy-Item "$env:VCToolsRedistDir\x64\Microsoft.VC143.CRT\$name.dll" "$package\bin" -ErrorAction Stop
        }
    }
    foreach ($program in Get-ChildItem "$package\bin\*.exe") {
        # One character for each byte.
        $text = [IO.File]::ReadAllText($program, [Text.Encoding]::GetEncoding(28591))
        foreach ($local in $env:USERPROFILE, $root, $target, $tools, $cargoHome) {
            # CMake writes paths with a slash.
            foreach ($form in $local, $local.Replace('\', '/')) {
                if ($text.Contains($form)) { throw "$($program.Name) contains $form" }
            }
        }
    }
    & cargo run -q --release --locked --manifest-path "$(Split-Path $PSScriptRoot)\Cargo.toml" -p sw8-notices -- `
        "$package\LICENSES.txt" x86_64-pc-windows-msvc $folder | Out-Host
    if ($LASTEXITCODE) { throw "the licences of $id failed" }
    $entry = & $cli --json addon digest $package
    if ($LASTEXITCODE) { throw "$cli cannot read the package of $id" }
    # Without the name of the user who builds it.
    & "$env:SystemRoot\System32\tar.exe" -czf "$out\sw8shop-addon-$id-$version-windows-x64.tar.gz" --numeric-owner `
        --uid 0 --gid 0 -C $work "sw8shop-addon-$id"
    if ($LASTEXITCODE) { throw "the archive of $id failed" }
    $entry
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# SPDX-License-Identifier: LGPL-2.1-or-later
# Packages the Windows release zip from a release build, then checks it: the CLI reports the right
# version, and the C example builds with MSVC against the shipped header and import library and runs
# on the Windows fixtures from a clean folder.
# Output: target\dist\audiocaps-<version>-windows-x86_64.zip and its .sha256.
# Run in the Windows dev guest, from the repository root:
#   cargo build --release --locked -p audiocaps-cli -p audiocaps-ffi
#   powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
$ErrorActionPreference = 'Stop'
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "audiocaps-$version-windows-x86_64"
$out = 'target\dist'
$d = "$out\$name"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
foreach ($sub in 'bin', 'lib', 'include', 'share\audiocaps\packs', 'share\doc\audiocaps') {
    New-Item -ItemType Directory -Force "$d\$sub" | Out-Null
}
Copy-Item target\release\audiocaps.exe, target\release\audiocaps.dll "$d\bin"
Copy-Item target\release\audiocaps.dll.lib "$d\lib\audiocaps.lib"
Copy-Item include\audiocaps.h "$d\include"
Copy-Item -Recurse schema "$d\share\audiocaps"
Copy-Item crates\audiocaps-rules\packs\rules-core.json, crates\audiocaps-rules\packs\quirks-core.json "$d\share\audiocaps\packs"
Copy-Item LICENSE, NOTICE, README.md, docs\CHANGELOG.md, docs\consumers.md, docs\rules.md, docs\WINDOWS.md "$d\share\doc\audiocaps"
Copy-Item -Recurse examples "$d\share\doc\audiocaps"

$fail = $false
$v = & "$d\bin\audiocaps.exe" --version
if ($v -notmatch "^audiocaps $([regex]::Escape($version)) ") { Write-Output "cli version FAIL: $v"; $fail = $true } else { Write-Output "cli version: $v" }

# The C example, built with MSVC against the package only, run from a clean folder.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$t = "$out\example"
New-Item -ItemType Directory -Force $t | Out-Null
Copy-Item "$d\bin\audiocaps.dll" $t
$cl = "call `"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && cl /nologo /W4 /WX /I`"$d\include`" examples\c\probe.c /Fo`"$t\\`" /Fe`"$t\probe.exe`" /link `"$d\lib\audiocaps.lib`""
cmd /c $cl
if ($LASTEXITCODE -ne 0) { Write-Output 'C example build FAIL'; $fail = $true } else { Write-Output 'C example build (MSVC, /W4 /WX): ok' }
foreach ($fx in 'win11-qemu-hda', 'synthetic-win-hdmi-tv') {
    $o = & "$t\probe.exe" "tests\fixtures\$fx" 2>&1
    if ($LASTEXITCODE -ne 0 -or -not ($o -match "^version $([regex]::Escape($version))$")) {
        Write-Output "C example on ${fx}: FAIL"; $o | Select-Object -First 5; $fail = $true
    } else {
        Write-Output "C example on ${fx}: ok ($(@($o).Count) lines)"
    }
}
Remove-Item -Recurse -Force $t

Compress-Archive -Path $d -DestinationPath "$out\$name.zip" -Force
$h = (Get-FileHash -Algorithm SHA256 "$out\$name.zip").Hash.ToLower()
Set-Content -NoNewline -Encoding ascii -Path "$out\$name.zip.sha256" -Value "$h  $name.zip`n"
$files = (Get-ChildItem -Recurse -File $d).Count
Write-Output "files: $files; $h  $name.zip"
if ($fail) { Write-Output 'package: FAIL'; exit 1 } else { Write-Output 'package: PASS' }

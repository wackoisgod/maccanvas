param(
    [Parameter(Mandatory)][string]$Sdk,
    [Parameter(Mandatory)][string]$Destination
)

$ErrorActionPreference = 'Stop'
$Sdk = (Resolve-Path -LiteralPath $Sdk).Path
$Destination = [IO.Path]::GetFullPath($Destination)
New-Item -ItemType Directory -Force -Path $Destination | Out-Null

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$installation = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$installation) { throw 'Visual Studio C++ x64 build tools were not found.' }
$build = Join-Path $Destination 'build'
New-Item -ItemType Directory -Force -Path $build | Out-Null
$env:MACCANVAS_FF_SDK = $Sdk
$env:MACCANVAS_FF_VS = Join-Path $installation 'Common7\Tools\VsDevCmd.bat'
$env:MACCANVAS_FF_SOURCE = Join-Path $PSScriptRoot '..\crates\native-hevc\ffmpeg\bridge.c'

Push-Location -LiteralPath $build
try {
    Set-Content -LiteralPath 'compile.cmd' -Encoding Ascii -Value @'
@echo off
call "%MACCANVAS_FF_VS%" -no_logo -arch=x64 -host_arch=x64
if errorlevel 1 exit /b 1
cl.exe /nologo /std:c11 /O2 /W4 /MT /LD /I"%MACCANVAS_FF_SDK%\include" "%MACCANVAS_FF_SOURCE%" /link /OUT:MacCanvas.FFmpeg.dll /LIBPATH:"%MACCANVAS_FF_SDK%\lib" avcodec.lib avutil.lib
if errorlevel 1 exit /b 1
dumpbin.exe /dependents MacCanvas.FFmpeg.dll
'@
    & cmd.exe /d /c compile.cmd
    if ($LASTEXITCODE -ne 0) { throw 'The MacCanvas FFmpeg bridge did not build.' }
} finally {
    Pop-Location
    Remove-Item Env:MACCANVAS_FF_SDK, Env:MACCANVAS_FF_VS, Env:MACCANVAS_FF_SOURCE
}

Copy-Item -LiteralPath (Join-Path $build 'MacCanvas.FFmpeg.dll') -Destination $Destination -Force
foreach ($name in @('avcodec-62.dll', 'avutil-60.dll', 'swresample-6.dll')) {
    Copy-Item -LiteralPath (Join-Path $Sdk "bin\$name") -Destination $Destination -Force
}
Copy-Item -LiteralPath (Join-Path $Sdk 'LICENSE.txt') -Destination (Join-Path $Destination 'FFmpeg-LICENSE.txt') -Force
Set-Content -LiteralPath (Join-Path $Destination 'Launch-FFmpeg.cmd') -Encoding Ascii -Value @'
@echo off
set "MACCANVAS_VIDEO_DECODER=ffmpeg"
start "" "%~dp0MacCanvas.exe"
'@

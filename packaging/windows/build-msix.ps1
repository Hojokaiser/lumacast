<#
  Builds dist\Lumacast_<version>_x64.msix.

  1. Cross-builds lumacast.exe and the icons in WSL (build-windows.sh).
  2. Fills in AppxManifest.xml, indexes the icons with MakePri and packs with MakeAppx
     (Windows SDK 10.0.19041 or later).

  Local test package (default): unsigned, installable on Windows 11 with
      Add-AppxPackage -AllowUnsigned .\dist\Lumacast_<version>_x64.msix   (as administrator)

  Store package: use the values from Partner Center > Product identity:
      .\build-msix.ps1 -IdentityName 12345Name.Lumacast -Publisher "CN=..." -PublisherDisplayName "Your name"
  Upload the .msix as it is; the Store signs it.
#>
param(
    [string]$IdentityName = "io.github.lumacast.Lumacast",
    [string]$Publisher = "CN=Lumacast Test, OID.2.25.311729368913984317654407730594956997722=1",
    [string]$PublisherDisplayName = "Lumacast",
    [string]$Distro = "Ubuntu-24.04",
    [switch]$SkipBuild
)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$work = Join-Path $root "build\windows"
$layout = Join-Path $work "msix-layout"

if (-not $SkipBuild) {
    $wslScript = (wsl -d $Distro -- wslpath -a ($PSScriptRoot + "\build-windows.sh").Replace('\', '/')).Trim()
    wsl -d $Distro -u root -- bash -lc "export CARGO_TARGET_DIR=/root/lumacast-target; bash '$wslScript'"
    if ($LASTEXITCODE -ne 0) { throw "build-windows.sh failed" }
}

$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $sdk) { throw "MakeAppx.exe not found: install the Windows SDK" }
$bin = $sdk.DirectoryName

$version = (Get-Content (Join-Path $work "version.txt")).Trim()
# MSIX allows four numbers and the Store wants the last to be 0: 2026.12.14.22.30 -> 2026.1214.2230.0
$v = $version.Split('.')
$msixVersion = "$($v[0]).$([int]($v[1] + $v[2])).$([int]($v[3] + $v[4])).0"
$manifest = Get-Content (Join-Path $PSScriptRoot "msix\AppxManifest.xml") -Raw
$manifest = $manifest.Replace("@IDENTITY_NAME@", [Security.SecurityElement]::Escape($IdentityName)).
    Replace("@PUBLISHER@", [Security.SecurityElement]::Escape($Publisher)).
    Replace("@PUBLISHER_DISPLAY_NAME@", [Security.SecurityElement]::Escape($PublisherDisplayName)).
    Replace("@VERSION@", $msixVersion)
[IO.File]::WriteAllText((Join-Path $layout "AppxManifest.xml"), $manifest, (New-Object Text.UTF8Encoding $false))

$priConfig = Join-Path $work "priconfig.xml"
& "$bin\makepri.exe" createconfig /cf $priConfig /dq en-US /pv 10.0.0 /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed" }
# One package, no resource packs: keep every scale in a single resources.pri.
$cfg = [xml](Get-Content $priConfig -Raw)
$cfg.SelectNodes("//packaging") | ForEach-Object { [void]$_.ParentNode.RemoveChild($_) }
$cfg.Save($priConfig)
Get-ChildItem $layout -Filter "resources*.pri" | Remove-Item
& "$bin\makepri.exe" new /pr $layout /cf $priConfig /mn (Join-Path $layout "AppxManifest.xml") /of (Join-Path $layout "resources.pri") /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri new failed" }

$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
$out = Join-Path $dist "Lumacast_${version}_x64.msix"
& "$bin\makeappx.exe" pack /d $layout /p $out /o
if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed" }
Get-Item $out | Select-Object Name, Length

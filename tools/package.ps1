# Assembles the Windows release package from a built CraftBackup.exe.
#
#   tools\package.ps1 -Exe target\x86_64-pc-windows-msvc\release\CraftBackup.exe -Out dist
#
# Writes:
#   <Out>\CraftBackup\                  the portable folder, ready to run
#   <Out>\CraftBackup-windows-x64.zip   that folder zipped: what the Javacrafter Launcher downloads
#   <Out>\release-entry.json            this release's entry for update.json

param(
    [Parameter(Mandatory)] [string]$Exe,
    [Parameter(Mandatory)] [string]$Out,
    [string[]]$Extra = @()
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

$root     = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$version  = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force $Out | Out-Null
$Out      = (Resolve-Path $Out).Path
$folder   = Join-Path $Out 'CraftBackup'
$zipPath  = Join-Path $Out 'CraftBackup-windows-x64.zip'
$manifest = 'launcher-manifest.json'

# Fresh program files, preserving any local data\ folder.
if (Test-Path $folder) {
    Get-ChildItem $folder -Force | Where-Object { $_.Name -ne 'data' } | Remove-Item -Recurse -Force
} else {
    New-Item -ItemType Directory -Force $folder | Out-Null
}

Copy-Item $Exe (Join-Path $folder 'CraftBackup.exe')
foreach ($f in $Extra) { Copy-Item $f $folder }
$extras = Join-Path $root 'package'
if (Test-Path $extras) { Copy-Item (Join-Path $extras '*') $folder -Recurse -Force }

$files = Get-ChildItem $folder -Recurse -File |
    Where-Object { $_.FullName -notlike (Join-Path $folder 'data\*') -and $_.Name -ne $manifest } |
    Sort-Object FullName |
    ForEach-Object {
        [ordered]@{
            path   = $_.FullName.Substring($folder.Length + 1).Replace('\', '/')
            size   = $_.Length
            sha256 = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
        }
    }

$json = [ordered]@{ version = $version; exe = 'CraftBackup.exe'; files = @($files) } | ConvertTo-Json -Depth 4
[IO.File]::WriteAllText((Join-Path $folder $manifest), $json, (New-Object Text.UTF8Encoding $false))

# Built entry by entry so zip entry paths always use forward slashes.
if (Test-Path $zipPath) { Remove-Item $zipPath }
$zip = [IO.Compression.ZipFile]::Open($zipPath, 'Create')
try {
    foreach ($f in @($files.path) + $manifest) {
        $src = Join-Path $folder ($f.Replace('/', '\'))
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $src, $f, 'Optimal')
    }
} finally { $zip.Dispose() }

$zipInfo = Get-Item $zipPath
$entry = [ordered]@{
    version = $version
    exe     = 'CraftBackup.exe'
    package = [ordered]@{
        name   = $zipInfo.Name
        size   = $zipInfo.Length
        sha256 = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLower()
    }
    files   = @($files)
}
[IO.File]::WriteAllText((Join-Path $Out 'release-entry.json'), ($entry | ConvertTo-Json -Depth 5),
    (New-Object Text.UTF8Encoding $false))

Write-Output "Packaged CraftBackup $version ($(@($files).Count) files) -> $zipPath"

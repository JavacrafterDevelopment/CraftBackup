# Folds one release into update.json or update-macos.json on the `updates` branch
# for JavacrafterDevelopment/Launcher.

param(
    [Parameter(Mandatory)] [string]$Entry,
    [Parameter(Mandatory)] [string]$Repo,
    [Parameter(Mandatory)] [string]$Tag,
    [Parameter(Mandatory)] [string]$UpdateJson,
    [switch]$Prerelease,
    [string]$Notes = '',
    [string]$Published = ''
)

$ErrorActionPreference = 'Stop'

$release = Get-Content $Entry -Raw | ConvertFrom-Json
$package = $release.package

$item = [ordered]@{
    version   = $release.version
    published = $(if ($Published) { $Published } else { (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ') })
    notes     = $Notes
    page      = "https://github.com/$Repo/releases/tag/$Tag"
    package   = [ordered]@{
        url    = "https://github.com/$Repo/releases/download/$Tag/$($package.name)"
        size   = $package.size
        sha256 = $package.sha256
    }
    exe       = $release.exe
    files     = @($release.files)
}

$channels = [ordered]@{}
if (Test-Path $UpdateJson) {
    $existing = Get-Content $UpdateJson -Raw | ConvertFrom-Json
    foreach ($p in $existing.channels.PSObject.Properties) { $channels[$p.Name] = $p.Value }
}

$channels['beta'] = $item
if (-not $Prerelease) { $channels['stable'] = $item }

$doc = [ordered]@{ schema = 1; channels = $channels }
[IO.File]::WriteAllText($UpdateJson, ($doc | ConvertTo-Json -Depth 8), (New-Object Text.UTF8Encoding $false))
Write-Output "update.json: $Tag -> $(if ($Prerelease) { 'beta' } else { 'stable + beta' })"

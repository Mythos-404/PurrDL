[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('^v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?\z')]
    [string]$Version,

    [ValidatePattern('^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+\z')]
    [string]$Repo = 'Mythos-404/PurrDL',

    [Parameter(Mandatory)]
    [ValidatePattern('^[a-fA-F0-9]{64}\z')]
    [string]$ZipSha256,

    [Parameter(Mandatory)]
    [ValidatePattern('^[a-fA-F0-9]{64}\z')]
    [string]$SetupSha256,

    [Parameter(Mandatory)]
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'
$Version = $Version -replace '^v', ''
$packaging = Split-Path -Parent $PSScriptRoot
$homepage = "https://github.com/$Repo"
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$scoop = Get-Content -Raw -Encoding utf8 -LiteralPath (Join-Path $packaging 'scoop/purrdl.json') | ConvertFrom-Json
$sourceHomepage = $scoop.homepage
$scoop.version = $Version
$scoop.homepage = $homepage
$auto = $scoop.autoupdate.architecture.'64bit'
$auto.url = $auto.url.Replace($sourceHomepage, $homepage)
$archive = $scoop.architecture.'64bit'
$archive.url = $auto.url.Replace('$version', $Version)
$archive.hash = $ZipSha256.ToLowerInvariant()
$scoop | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $OutDir 'purrdl.json') -Encoding utf8NoBOM

# Only replace single-line scalars; preserve the schema comments and localized text.
$setupUrl = $archive.url -replace '\.zip$', '-setup.exe'
$setupHash = $SetupSha256.ToUpperInvariant()
# Numeric-looking hashes must still parse as YAML strings.
if ($setupHash -cmatch '^[0-9]+(E[0-9]+)?$') { $setupHash = '"' + $setupHash + '"' }
foreach ($file in Get-ChildItem -LiteralPath (Join-Path $packaging 'winget') -Filter '*.yaml' -File) {
    $yaml = (Get-Content -LiteralPath $file.FullName -Raw -Encoding utf8).Replace($sourceHomepage, $homepage)
    $yaml = $yaml -replace '(?m)^PackageVersion: \S+', "PackageVersion: $Version"
    $yaml = $yaml -replace '(?m)^ReleaseNotesUrl: \S+', "ReleaseNotesUrl: $homepage/releases/tag/v$Version"
    $yaml = $yaml -replace 'InstallerUrl: \S+', "InstallerUrl: $setupUrl"
    $yaml = $yaml -replace 'InstallerSha256: \S+', "InstallerSha256: $setupHash"
    Set-Content -LiteralPath (Join-Path $OutDir $file.Name) -Value $yaml -Encoding utf8NoBOM -NoNewline
}

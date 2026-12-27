$ErrorActionPreference = 'Stop'
$packaging = Split-Path -Parent $PSScriptRoot

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Find-Makensis {
    $command = Get-Command makensis -CommandType Application -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    if ($IsWindows) {
        $paths = @(
            "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
            "$env:ProgramFiles\NSIS\makensis.exe"
            "$env:LOCALAPPDATA\Programs\NSIS\makensis.exe"
            "$env:NSISDIR\Bin\makensis.exe"
            "$env:SCOOP\apps\nsis\current\bin\makensis.exe"
            "$HOME\scoop\apps\nsis\current\bin\makensis.exe"
            'D:\Scoop\apps\nsis\current\bin\makensis.exe'
        )
        foreach ($path in $paths) {
            if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
        }
    }
}

$scoop = Get-Content -LiteralPath (Join-Path $packaging 'scoop/purrdl.json') -Raw | ConvertFrom-Json
Assert-True (($scoop.bin -join ',') -ceq 'purrdl.exe,pdl.exe') 'Unexpected Scoop binaries'
Assert-True ($scoop.shortcuts.Count -eq 1 -and ($scoop.shortcuts[0] -join ',') -ceq 'purrdl.exe,PurrDL') 'Invalid Scoop shortcut'
Assert-True ($scoop.autoupdate.architecture.'64bit'.url.Replace('$version', $scoop.version) -ceq $scoop.architecture.'64bit'.url) 'Invalid Scoop autoupdate URL'
Assert-True ($scoop.autoupdate.hash.url -ceq '$baseurl/SHA256SUMS.txt') 'Invalid Scoop checksum URL'
Write-Host 'Scoop manifest OK'

$tempDir = Join-Path $packaging ('.test-' + [IO.Path]::GetRandomFileName())
New-Item -ItemType Directory -Path $tempDir | Out-Null
try {
    $version = '0.5.0'
    $repo = 'example/PurrDL'
    $zipHash = 'A0b1' * 16
    $setupHash = 'c2D3' * 16
    $outDir = Join-Path $tempDir 'manifests'
    & (Join-Path $PSScriptRoot 'stamp-manifests.ps1') -Version "v$version" -Repo $repo `
        -ZipSha256 $zipHash -SetupSha256 $setupHash -OutDir $outDir

    $asset = "https://github.com/$repo/releases/download/v$version/purrdl-v$version-x86_64-pc-windows-msvc"
    $json = Get-Content -LiteralPath (Join-Path $outDir 'purrdl.json') -Raw
    $stamped = $json | ConvertFrom-Json
    Assert-True ($stamped.version -ceq $version) 'Version was not normalized'
    Assert-True ($stamped.architecture.'64bit'.url -ceq "$asset.zip") 'Wrong archive URL'
    Assert-True ($stamped.architecture.'64bit'.hash -ceq $zipHash.ToLowerInvariant()) 'Wrong Scoop hash or casing'
    Assert-True ($stamped.autoupdate.architecture.'64bit'.url.Replace('$version', $version) -ceq "$asset.zip") 'Broken Scoop autoupdate'

    $templates = @(
        'PurrDL.PurrDL.yaml'
        'PurrDL.PurrDL.installer.yaml'
        'PurrDL.PurrDL.locale.zh-CN.yaml'
        'PurrDL.PurrDL.locale.en-US.yaml'
    )
    $allText = $json
    foreach ($name in $templates) {
        $lines = Get-Content -LiteralPath (Join-Path $outDir $name)
        Assert-True ($lines -ccontains "PackageVersion: $version") "Wrong PackageVersion in $name"
        if ($name -like '*.installer.yaml') {
            Assert-True ($lines.Trim() -ccontains "InstallerUrl: $asset-setup.exe") 'Wrong installer URL'
            Assert-True ($lines.Trim() -ccontains "InstallerSha256: $($setupHash.ToUpperInvariant())") 'Wrong WinGet hash or casing'
        } elseif ($name -like '*.locale.*') {
            Assert-True ($lines -ccontains "ReleaseNotesUrl: https://github.com/$repo/releases/tag/v$version") "Wrong release notes URL in $name"
        }
        $allText += $lines -join "`n"
    }
    Assert-True ($allText -notmatch '0{64}|\{\{|\$\{|__[A-Z0-9_]+__|@[A-Z0-9_]+@') 'Unresolved template value'
    Assert-True (-not $allText.Contains($scoop.homepage)) 'Original repository URL in stamped output'
    Write-Host 'Stamped Scoop and WinGet manifests OK'

    $makensis = Find-Makensis
    if ($makensis) {
        $stage = Join-Path $tempDir 'test files'
        New-Item -ItemType Directory -Path $stage | Out-Null
        foreach ($name in 'purrdl.exe', 'pdl.exe', 'README.md', 'README.en.md', 'LICENSE') {
            Set-Content -LiteralPath (Join-Path $stage $name) -Value "Test payload: $name"
        }
        $setup = Join-Path $tempDir 'test setup.exe'
        $script = Join-Path $packaging 'windows/installer.nsi'
        & $makensis -V2 -WX "-DVERSION=$version" "-DDIST_DIR=$stage" "-DOUT_FILE=$setup" $script
        if ($LASTEXITCODE -ne 0) { throw "makensis exited with $LASTEXITCODE" }
        Assert-True ((Get-Item -LiteralPath $setup).Length -gt 0) 'NSIS did not build an installer'
        Write-Host "NSIS installer compilation OK ($makensis)"
    } else {
        Write-Warning 'makensis not found; skipped NSIS compilation.'
    }
} finally {
    Remove-Item -LiteralPath $tempDir -Recurse -Force
}

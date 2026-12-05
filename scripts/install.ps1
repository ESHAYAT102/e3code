# Builds e3code and installs it in the user's binary directory.
& {
    $ErrorActionPreference = 'Stop'
    $pathSeparator = [IO.Path]::PathSeparator

    function Install-Dependency($Name, $Package) {
        if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
            throw "Install $Name and reopen PowerShell, then retry."
        }
        if ((Read-Host "Install $Name with winget? [y/N]") -notmatch '^(y|yes)$') {
            throw "$Name is required to build e3code."
        }
        & winget install --exact --id $Package --source winget
        if ($LASTEXITCODE -ne 0) { throw "winget could not install $Name." }

        foreach ($scope in @('Machine', 'User')) {
            $path = [Environment]::GetEnvironmentVariable('Path', $scope)
            if ($path) { $env:Path = "$env:Path$pathSeparator$([Environment]::ExpandEnvironmentVariables($path))" }
        }
    }

    $installDir = if ($env:XDG_BIN_HOME) { $env:XDG_BIN_HOME } else { Join-Path $HOME '.local\bin' }
    $installDir = [IO.Path]::GetFullPath($installDir)
    $repo = if ($env:E3CODE_REPO) { $env:E3CODE_REPO } else { 'https://get.eshayat.com/e3code.git' }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $env:Path = "$(Join-Path $cargoHome 'bin')$pathSeparator$env:Path"

    $source = $null
    if ($PSCommandPath -and $PSScriptRoot) {
        $root = Split-Path -Parent $PSScriptRoot
        if (Test-Path -LiteralPath (Join-Path $root 'crates\tui\Cargo.toml')) { $source = $root }
    }
    if (-not $source -and -not (Get-Command git -ErrorAction SilentlyContinue)) {
        Install-Dependency 'Git' 'Git.Git'
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Install-Dependency 'Rust' 'Rustlang.Rustup'
    }

    $cargoVersion = & cargo --version
    if ($LASTEXITCODE -ne 0 -or $cargoVersion -notmatch '^cargo (\d+\.\d+\.\d+)' -or
        [version]$Matches[1] -lt [version]'1.89.0') {
        throw 'Rust 1.89 or newer is required. Run rustup update stable, then retry.'
    }
    $hostLine = & rustc -vV | Where-Object { $_ -like 'host: *' }
    if ($LASTEXITCODE -ne 0 -or -not $hostLine) { throw 'Could not determine the Rust host target.' }
    $target = $hostLine.Substring(6)

    $id = [Guid]::NewGuid().ToString('N')
    $work = Join-Path ([IO.Path]::GetTempPath()) "e3code-$id"
    $staged = Join-Path $installDir ".e3code-$id.new"
    $backup = Join-Path $installDir ".e3code-$id.old"
    $binary = Join-Path $installDir 'e3code.exe'

    try {
        New-Item -ItemType Directory -Path $work | Out-Null
        if (-not $source) {
            $source = Join-Path $work 'source'
            Write-Host "Cloning $repo"
            & git clone --depth 1 -- $repo $source
            if ($LASTEXITCODE -ne 0) { throw 'Could not clone e3code.' }
        }

        Write-Host 'Building e3code'
        $targetDir = Join-Path $work 'target'
        $previousRevision = $env:E3CODE_BUILD_REVISION
        try {
            $env:E3CODE_BUILD_REVISION = $null
            if ((Test-Path -LiteralPath (Join-Path $source '.git')) -and
                (Get-Command git -ErrorAction SilentlyContinue)) {
                $changes = & git -C $source status --porcelain
                if ($LASTEXITCODE -eq 0 -and -not $changes) {
                    $revision = & git -C $source rev-parse HEAD
                    if ($LASTEXITCODE -eq 0) { $env:E3CODE_BUILD_REVISION = $revision }
                }
            }
            & cargo build --release --locked --target $target --target-dir $targetDir --manifest-path (Join-Path $source 'Cargo.toml') -p e3code
            if ($LASTEXITCODE -ne 0) {
                throw 'Build failed. For the MSVC Rust toolchain, install Visual Studio Build Tools with Desktop development with C++.'
            }
        }
        finally {
            $env:E3CODE_BUILD_REVISION = $previousRevision
        }

        New-Item -ItemType Directory -Force -Path $installDir | Out-Null
        Copy-Item -LiteralPath (Join-Path $targetDir "$target\release\e3code.exe") -Destination $staged

        # Windows can rename a running executable. Keep the old copy until the new one is in place.
        $hadBinary = [IO.File]::Exists($binary)
        if ($hadBinary) { [IO.File]::Move($binary, $backup) }
        try {
            [IO.File]::Move($staged, $binary)
        }
        catch {
            if ($hadBinary) { [IO.File]::Move($backup, $binary) }
            throw
        }
        # A previous updater may have left its running image here until it exited.
        Get-ChildItem -LiteralPath $installDir -Filter '.e3code-*.old' -File -Force |
            Where-Object { $_.Name -match '^\.e3code-[a-f0-9]{32}\.old$' } |
            Remove-Item -Force -ErrorAction SilentlyContinue

        Write-Host "Installed $binary"
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $entries = @($userPath -split $pathSeparator | Where-Object { $_ })
        if ($entries -notcontains $installDir) {
            [Environment]::SetEnvironmentVariable('Path', (($entries + $installDir) -join $pathSeparator), 'User')
        }
        if (($env:Path -split $pathSeparator) -notcontains $installDir) {
            $env:Path = "$env:Path$pathSeparator$installDir"
        }
        if (-not (Get-Command t3 -ErrorAction SilentlyContinue)) {
            Write-Host 'Install the T3 Code CLI for automatic local startup, or connect with a pairing link.'
        }
    }
    finally {
        if (Test-Path -LiteralPath $staged) { Remove-Item -LiteralPath $staged -Force }
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

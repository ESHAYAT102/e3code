# Removes e3code from its user installation directory.
param([switch]$Purge)

& {
    param([switch]$Purge)
    $ErrorActionPreference = 'Stop'

    $installDir = if ($env:XDG_BIN_HOME) { $env:XDG_BIN_HOME } else { Join-Path $HOME '.local\bin' }
    $binary = Join-Path ([IO.Path]::GetFullPath($installDir)) 'e3code.exe'
    if (Test-Path -LiteralPath $binary -PathType Leaf) {
        Remove-Item -LiteralPath $binary -Force
        Write-Host "Removed $binary"
    } else {
        Write-Host "e3code is not installed in $installDir"
    }

    if (Test-Path -LiteralPath $installDir -PathType Container) {
        Get-ChildItem -LiteralPath $installDir -Filter '.e3code-*.old' -File -Force |
            Where-Object { $_.Name -match '^\.e3code-[a-f0-9]{32}\.old$' } |
            ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
    }

    if ($Purge) {
        $configRoot = if ($env:XDG_CONFIG_HOME) { $env:XDG_CONFIG_HOME } else { Join-Path $HOME '.config' }
        $paths = (Join-Path $HOME '.e3code'), (Join-Path $configRoot 'e3code')
        foreach ($path in $paths) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Recurse -Force
                Write-Host "Removed $path"
            }
        }
    } else {
        Write-Host 'Kept your sign-in and settings. Use -Purge to remove them.'
    }
} -Purge:$Purge

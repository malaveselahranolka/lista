# Lista uninstaller: stops Lista, removes its startup entry, its Start menu entry and its folder. Settings in %APPDATA%\Lista stay.
#   irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/uninstall.ps1 | iex
& {
    $ErrorActionPreference = 'Stop'
    $dir = if ($env:LISTA_INSTALL_DIR) { $env:LISTA_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\Lista' }
    $inDir = { param($p) $p -and $p.Trim('"').StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) }

    $running = @(Get-Process -Name lista -ErrorAction SilentlyContinue | Where-Object { & $inDir $_.Path })
    if ($running.Count -gt 0) {
        $running | Stop-Process -Force
        Start-Sleep -Milliseconds 700
    }

    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $entry = (Get-ItemProperty -Path $run -Name Lista -ErrorAction SilentlyContinue).Lista
    if (& $inDir $entry) { Remove-ItemProperty -Path $run -Name Lista }

    $lnk = Join-Path ([Environment]::GetFolderPath('Programs')) ('Li' + [char]0x0161 + 'ta.lnk')
    if ((Test-Path -LiteralPath $lnk) -and (& $inDir (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath)) {
        Remove-Item -LiteralPath $lnk -Force
    }

    if (Test-Path -Path $dir) { Remove-Item -Path $dir -Recurse -Force }
    Write-Host "Lista is removed. Its settings stay in $env:APPDATA\Lista; delete that folder to remove them too."
}

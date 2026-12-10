# Lista installer: puts the latest release into %LOCALAPPDATA%\Programs\Lista, adds it to the Start menu
# and starts it. No admin rights.
#   irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/install.ps1 | iex
# Optional: LISTA_INSTALL_DIR (other folder), LISTA_NO_START=1 (install only), LISTA_NO_SHORTCUT=1 (no Start
# menu entry), LISTA_RELEASE_URL (other source).
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $base = if ($env:LISTA_RELEASE_URL) { $env:LISTA_RELEASE_URL.TrimEnd('/') } else { 'https://github.com/malaveselahranolka/lista/releases/latest/download' }
    $dir = if ($env:LISTA_INSTALL_DIR) { $env:LISTA_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\Lista' }
    $start = -not $env:LISTA_NO_START

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('lista-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $zip = Join-Path $tmp 'Lista-x64.zip'
        $sum = Join-Path $tmp 'Lista-x64.zip.sha256'
        Write-Host 'Downloading Lista...'
        Invoke-WebRequest -Uri "$base/Lista-x64.zip" -OutFile $zip -UseBasicParsing
        Invoke-WebRequest -Uri "$base/Lista-x64.zip.sha256" -OutFile $sum -UseBasicParsing
        $want = ((Get-Content -Path $sum -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        $got = (Get-FileHash -Path $zip -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($want -ne $got) { throw 'The download does not match its checksum. Nothing was installed.' }

        # Lista runs once per user: stop the copy in the target folder, and any other copy when starting this one.
        $running = @(Get-Process -Name lista -ErrorAction SilentlyContinue | Where-Object {
            $start -or ($_.Path -and $_.Path.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase))
        })
        if ($running.Count -gt 0) {
            $running | Stop-Process -Force
            Start-Sleep -Milliseconds 700
        }

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Expand-Archive -Path $zip -DestinationPath $dir -Force
        Get-ChildItem -Path $dir -File | Unblock-File
    } finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    $exe = Join-Path $dir 'lista.exe'
    if (-not $env:LISTA_NO_SHORTCUT) {
        # Start menu entry named with s-caron (built from its char code: this file stays plain ASCII)
        $lnk = Join-Path ([Environment]::GetFolderPath('Programs')) ('Li' + [char]0x0161 + 'ta.lnk')
        $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
        $shortcut.TargetPath = $exe
        $shortcut.WorkingDirectory = $dir
        $shortcut.Description = 'AI usage limits in the taskbar'
        $shortcut.Save()
    }

    if ($start) { Start-Process -FilePath $exe }
    Write-Host "Lista is installed in $dir"
    Write-Host 'To approve Claude Code requests from Lista, use this hook command (see SCHVALOVANI.md):'
    Write-Host ('  "{0} --wait 120"' -f ((Join-Path $dir 'lista-hook.exe') -replace '\\', '/'))
}

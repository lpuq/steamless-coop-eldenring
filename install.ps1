# Installs or updates Steamless Co-op in Elden Ring's Game folder. Run it in that folder.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $from = if ($env:STEAMLESS_URL) { $env:STEAMLESS_URL } else { 'https://github.com/lpuq/steamless-coop-eldenring/releases/latest/download' }

    $here = (Get-Location).ProviderPath
    $game = @($here, (Join-Path $here 'Game'), "${env:ProgramFiles(x86)}\Steam\steamapps\common\ELDEN RING\Game") |
        Where-Object { Test-Path -LiteralPath (Join-Path $_ 'eldenring.exe') } | Select-Object -First 1
    if (-not $game) {
        Write-Host "Elden Ring isn't here. Open PowerShell in the game's Game folder, the one with eldenring.exe, and try again." -ForegroundColor Yellow
        return
    }
    if ((Split-Path $game -Leaf) -eq 'Game-ERSC') {
        Write-Host 'This is the co-op copy. Use the normal Game folder next to it.' -ForegroundColor Yellow
        return
    }

    $temp = Join-Path ([IO.Path]::GetTempPath()) ('steamless-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temp | Out-Null
    try {
        $sums = Join-Path $temp 'SHA256SUMS'
        Invoke-WebRequest -UseBasicParsing "$from/SHA256SUMS" -OutFile $sums
        $line = Get-Content -LiteralPath $sums | Where-Object { $_ -match '^[0-9a-f]{64} [ *]Steamless-Coop-[A-Za-z0-9.-]+-Windows\.zip$' } | Select-Object -First 1
        if (-not $line) { throw 'The newest release has no version for Windows.' }
        $sum = $line.Substring(0, 64)
        $name = $line.Substring(66)
        $zip = Join-Path $temp $name
        Write-Host "Downloading $name"
        Invoke-WebRequest -UseBasicParsing "$from/$name" -OutFile $zip
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $sum) { throw 'The download is damaged. Nothing was installed.' }
        $files = Join-Path $temp 'files'
        Expand-Archive -LiteralPath $zip -DestinationPath $files
        Get-ChildItem -LiteralPath $files | Copy-Item -Destination $game -Recurse -Force
        Write-Host "Installed in $game"
        Write-Host 'Open steamless_launcher there to play.'
    } catch {
        Write-Host "Steamless Co-op wasn't installed. $($_.Exception.Message)" -ForegroundColor Red
        Write-Host 'If the launcher or the game is running, close it and try again.'
    } finally {
        Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

<#
.SYNOPSIS
  Install, upgrade or remove the FerretLink endpoint silently (RMM, Group Policy).
.DESCRIPTION
  Run as Administrator or SYSTEM from the folder holding ferretlink-service.exe
  and ferretlink-endpoint.exe.

  First install:  install.ps1 -Url wss://HOST/agent/ws -Enrol KEY [-Ca server-ca.pem]
  Upgrade:        install.ps1                (keeps the server and credentials)
  Remove:         install.ps1 -Uninstall     (also removes credentials)
                  install.ps1 -Uninstall -KeepData

  An enrolment key is for one site and expires; treat it as a secret and revoke
  it in the Console when a rollout is finished.
.OUTPUTS
  Exit code 0 on success, 1 on failure.
#>
[CmdletBinding()]
param(
    [string]$Url,
    [string]$Enrol,
    [string]$Ca,
    [switch]$Uninstall,
    [switch]$KeepData
)

$ErrorActionPreference = 'Stop'
$serviceName = 'FerretLink'
# Many RMM agents run 32-bit PowerShell: still use the real Program Files.
$programFiles = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
$target = Join-Path $programFiles 'FerretLink'
$data = Join-Path $env:ProgramData 'FerretLink'
$binaries = 'ferretlink-service.exe', 'ferretlink-endpoint.exe'

function Stop-FerretLink {
    $svc = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
    if ($svc -and $svc.Status -ne 'Stopped') {
        Stop-Service -Name $serviceName -Force
        $svc.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
    }
    # The tray app and any session helpers keep the files open.
    Get-Process -Name 'ferretlink-endpoint', 'ferretlink-service' -ErrorAction SilentlyContinue |
        Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1
}

try {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]$identity
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run this as Administrator or SYSTEM.'
    }

    if ($Uninstall) {
        $installed = Join-Path $target 'ferretlink-service.exe'
        Stop-FerretLink
        if (Test-Path $installed) {
            $arguments = @('uninstall')
            if (-not $KeepData) { $arguments += '--purge' }
            & $installed @arguments
            if ($LASTEXITCODE -ne 0) { throw "uninstall failed (exit $LASTEXITCODE)" }
        }
        Remove-Item -Path $target -Recurse -Force -ErrorAction SilentlyContinue
        Write-Output 'FerretLink removed.'
        exit 0
    }

    $firstInstall = -not (Test-Path (Join-Path $data 'config.json'))
    if ($firstInstall -and -not $Url) {
        throw 'First install needs -Url wss://HOST/agent/ws'
    }
    if ($Url -and $Url -notmatch '^wss://[A-Za-z0-9.\-\[\]:]+/agent/ws$') {
        throw '-Url must look like wss://HOST/agent/ws'
    }
    foreach ($file in $binaries) {
        if (-not (Test-Path (Join-Path $PSScriptRoot $file))) { throw "$file isn't next to this script." }
    }
    if ($Ca -and -not (Test-Path $Ca)) { throw "CA file not found: $Ca" }

    Stop-FerretLink
    New-Item -ItemType Directory -Path $target -Force | Out-Null
    foreach ($file in $binaries) {
        Copy-Item -Path (Join-Path $PSScriptRoot $file) -Destination $target -Force
    }

    $arguments = @('install')
    if ($Url) { $arguments += '--url', $Url }
    if ($Ca) { $arguments += '--ca', (Resolve-Path $Ca).Path }
    if ($Enrol) { $arguments += '--enrol', $Enrol }
    & (Join-Path $target 'ferretlink-service.exe') @arguments
    if ($LASTEXITCODE -ne 0) { throw "service install failed (exit $LASTEXITCODE)" }

    $webview = 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    if (-not (Test-Path $webview)) {
        Write-Warning 'WebView2 runtime not found: the chat and consent window needs it.'
    }
    Write-Output 'FerretLink installed.'
    exit 0
}
catch {
    Write-Output "FerretLink install failed: $($_.Exception.Message)"
    exit 1
}

[CmdletBinding()]
param([string]$ExecutablePath)
$ErrorActionPreference = 'Stop'
if (!$ExecutablePath) {
    $candidates = @((Join-Path $PSScriptRoot '../target/release/winfinder-mcp.exe'), (Join-Path $PSScriptRoot '../winfinder-mcp.exe'), (Join-Path $PSScriptRoot 'winfinder-mcp.exe'))
    $ExecutablePath = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (!$ExecutablePath) { throw 'Build winfinder-mcp.exe first, or specify -ExecutablePath.' }
}
$resolvedMcp = (Resolve-Path -LiteralPath $ExecutablePath).ProviderPath
if (!(Test-Path -LiteralPath $resolvedMcp -PathType Leaf)) { throw 'Build winfinder-mcp.exe first.' }
$codexCommand = Get-Command codex -ErrorAction Stop
& $codexCommand.Source mcp add winfinder -- $resolvedMcp
if ($LASTEXITCODE -ne 0) { throw 'Codex MCP registration failed.' }
Write-Output 'Registered winfinder. Restart Codex or start a new conversation to load its tools.'

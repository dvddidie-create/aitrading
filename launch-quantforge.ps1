Set-Location "C:\Users\david\quantforge"

$env:LLAMA_ARG_MOE_CACHE_MIB = "0"
$ollamaCmd = Get-Command ollama -ErrorAction SilentlyContinue
if ($ollamaCmd) {
    try {
        Invoke-RestMethod -Uri "http://127.0.0.1:11434/api/tags" -TimeoutSec 1 | Out-Null
    } catch {
        Write-Host "Starting Ollama with MoE cache disabled..." -ForegroundColor Cyan
        Start-Process $ollamaCmd.Source -ArgumentList "serve" -WindowStyle Hidden
        for ($i = 0; $i -lt 10; $i++) {
            try {
                Invoke-RestMethod -Uri "http://127.0.0.1:11434/api/tags" -TimeoutSec 1 | Out-Null
                break
            } catch { Start-Sleep -Seconds 1 }
        }
    }
}

try {
    Invoke-WebRequest -Uri "http://127.0.0.1:3030" -TimeoutSec 1 | Out-Null
    Start-Process "http://127.0.0.1:3030"
    exit 0
} catch {}

Start-Job -ScriptBlock {
    Start-Sleep -Seconds 2
    Start-Process "http://127.0.0.1:3030"
} | Out-Null

& "C:\Users\david\quantforge\target\release\quantforge-agent.exe" --serve
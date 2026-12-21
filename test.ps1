$keyFile = Join-Path $PSScriptRoot "APIKeys.key"
if (-not (Test-Path -LiteralPath $keyFile)) {
  Write-Host "未找到密钥文件: $keyFile" -ForegroundColor Red
  exit 1
}
$keyText = Get-Content -Raw -LiteralPath $keyFile
$match = [regex]::Match($keyText, '(?im)^\s*hy\s*:?\s*\r?\n\s*(sk-[A-Za-z0-9_-]+)')
if (-not $match.Success) {
  Write-Host "未在 $keyFile 中找到 hy 的 api key" -ForegroundColor Red
  exit 1
}
$apiKey = $match.Groups[1].Value

$body = @{
  model    = "hy4-flash"
  stream   = $true
  messages = @(
    @{ role = "user"; content = "Reply with OK only." }
  )
} | ConvertTo-Json -Depth 5

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$firstByteMs = $null
$reasoningHits = 0
$contentOut = New-Object System.Text.StringBuilder

$req = [System.Net.Http.HttpRequestMessage]::new(
  [System.Net.Http.HttpMethod]::Post,
  "http://127.0.0.1:18080/v1/chat/completions"
)
$req.Headers.Authorization = [System.Net.Http.Headers.AuthenticationHeaderValue]::new("Bearer", $apiKey)
$req.Content = [System.Net.Http.StringContent]::new($body, [System.Text.Encoding]::UTF8, "application/json")

$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(30)

try {
  $resp = $client.SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
}
catch {
  $ex = $_.Exception
  while ($ex.InnerException) { $ex = $ex.InnerException }
  Write-Host "请求未到达/未收到响应: $($ex.Message)" -ForegroundColor Red
  exit 1
}

if (-not $resp.IsSuccessStatusCode) {
  $errText = if ($resp.Content) { $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult() } else { "" }
  Write-Host "HTTP $([int]$resp.StatusCode) $($resp.ReasonPhrase): $errText" -ForegroundColor Red
  exit 1
}

$stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
$reader = New-Object System.IO.StreamReader($stream)

while (-not $reader.EndOfStream) {
  $line = $reader.ReadLine()
  if ($null -eq $firstByteMs -and $line) { $firstByteMs = $sw.ElapsedMilliseconds }
  if ($line -match '^data:\s*(\{.*\})$') {
    $chunk = $Matches[1] | ConvertFrom-Json
    $delta = $chunk.choices[0].delta
    if ($delta.PSObject.Properties.Name -contains "reasoning_content" -and $null -ne $delta.reasoning_content -and $delta.reasoning_content -ne "") {
      $reasoningHits++
    }
    if ($delta.content) { [void]$contentOut.Append($delta.content) }
  }
}

Write-Host ("TTFB: {0} ms | Total: {1} ms | reasoning_content hits: {2}" -f $firstByteMs, $sw.ElapsedMilliseconds, $reasoningHits)
Write-Host ("Content: {0}" -f $contentOut.ToString())
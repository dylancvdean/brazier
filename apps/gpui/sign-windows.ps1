$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$signTool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
  Sort-Object FullName -Descending | Select-Object -First 1
if (!$signTool) { throw 'Missing Windows SDK signing tool' }
$cert = Join-Path $env:RUNNER_TEMP 'brazier.p12'
try {
  [IO.File]::WriteAllBytes($cert, [Convert]::FromBase64String($env:CSC_LINK))
  foreach ($file in Get-ChildItem -LiteralPath $env:GPUI_STAGE -Filter '*.exe') {
    & $signTool.FullName sign /f $cert /p $env:CSC_KEY_PASSWORD /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $file.FullName
    & $signTool.FullName verify /pa $file.FullName
  }
} finally {
  Remove-Item -LiteralPath $cert -ErrorAction SilentlyContinue
}

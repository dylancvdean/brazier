# Paths are passed as data, never interpolated into PowerShell source.
$ErrorActionPreference = 'Stop'
$setup = $env:BRAZIER_SETUP
try {
    $parent = Get-Process -Id $env:BRAZIER_PARENT -ErrorAction SilentlyContinue
    if ($parent -and !$parent.WaitForExit(60000)) { throw 'Brazier did not exit.' }
    if ((Get-FileHash -LiteralPath $setup -Algorithm SHA512).Hash -ne $env:BRAZIER_SHA512) {
        throw 'The update package changed after verification.'
    }
    # NSIS requires /D to be unquoted and last, including for paths with spaces.
    $installer = Start-Process -FilePath $setup -ArgumentList ('/S --updated /D=' + $env:BRAZIER_ROOT) -Wait -PassThru
    if ($installer.ExitCode -ne 0) { throw ('Installer failed with code ' + $installer.ExitCode) }
    $app = Join-Path $env:BRAZIER_ROOT 'brazier.exe'
    $child = Start-Process -FilePath $app -WorkingDirectory $env:BRAZIER_ROOT -PassThru
    if ($env:BRAZIER_PACKAGE_SMOKE) {
        $null = $child.Handle
        if (!$child.WaitForExit(120000)) {
            Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue
            throw 'Updated app timed out.'
        }
        $child.WaitForExit()
        if ($child.ExitCode -ne 0) { throw ('Updated app failed to start (exit code ' + $child.ExitCode + ').') }
    }
} catch {
    if ($env:BRAZIER_PACKAGE_SMOKE) { throw }
    Add-Type -AssemblyName System.Windows.Forms
    [System.Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Brazier update failed')
} finally {
    Remove-Item -LiteralPath $setup -Force -ErrorAction SilentlyContinue
}

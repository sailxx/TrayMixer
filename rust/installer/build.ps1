param(
    [string] $Mixer,
    [string] $OutputDirectory,
    [switch] $Test
)

$ErrorActionPreference = 'Stop'
if (!$Mixer) {
    $Mixer = Join-Path $PSScriptRoot '../target/x86_64-pc-windows-msvc/release/traymixer.exe'
    if (!(Test-Path -LiteralPath $Mixer)) {
        $Mixer = Join-Path $PSScriptRoot '../target/release/traymixer.exe'
    }
}
if (!$OutputDirectory) { $OutputDirectory = Join-Path $PSScriptRoot '../target/installer' }
$Mixer = (Resolve-Path -LiteralPath $Mixer).Path
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$null = New-Item -ItemType Directory -Force -Path $OutputDirectory

$compiler = Join-Path $env:SystemRoot 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
$icon = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../TrayMixer.ico')).Path
$output = Join-Path $OutputDirectory 'TrayMixer-Setup.exe'
$installer = Join-Path $PSScriptRoot '../../installer'
$sources = @('Setup.cs', 'SetupForm.cs', 'InstallSnapshot.cs') | ForEach-Object { Join-Path $installer $_ }
$common = @('/nologo', '/codepage:65001', '/platform:x64', '/optimize+', '/r:System.Windows.Forms.dll',
    '/r:System.Drawing.dll', '/r:Microsoft.CSharp.dll',
    "/win32manifest:$(Join-Path $installer 'setup.manifest')", "/win32icon:$icon",
    "/resource:$Mixer,TrayMixer.Payload")

function Compile([string[]] $Arguments) {
    & $compiler @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Installer compilation failed with code $LASTEXITCODE." }
}

Compile ($common + @('/target:winexe', "/out:$output") + $sources)
$checksum = (Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
"$checksum  TrayMixer-Setup.exe" | Set-Content -LiteralPath "$output.sha256" -Encoding Ascii -NoNewline
if ($Test) {
    foreach ($stub in @{ TestStub = 'BASELINE'; OlderStub = 'OLDER'; FailingResetStub = 'RESET_FAIL'; NewerStub = 'NEWER' }.GetEnumerator()) {
        Compile @('/nologo', '/target:exe', "/define:$($stub.Value)",
            "/out:$(Join-Path $OutputDirectory "$($stub.Key).exe")", (Join-Path $installer 'TestStub.cs'))
    }
    $tests = Join-Path $OutputDirectory 'InstallerTests.exe'
    Compile ($common + @('/target:exe', '/main:InstallerTests', "/out:$tests") +
        $sources + (Join-Path $PSScriptRoot 'InstallerTests.cs'))
    & $tests
    if ($LASTEXITCODE -ne 0) { throw "Installer tests failed with code $LASTEXITCODE." }
}
Write-Output $output

param(
    [ValidateSet('Debug', 'Release')]
    [string]$Configuration = 'Debug',
    [ValidateSet('Win32', 'x64')]
    [string]$Platform = 'x64',
    [string]$DllPath
)

$ErrorActionPreference = 'Stop'

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $powershellExecutable = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh.exe' } else { 'powershell.exe' }
    $powershellPath = Join-Path $PSHOME $powershellExecutable
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Configuration $Configuration -Platform $Platform"
    if ($DllPath) {
        $arguments += " -DllPath `"$DllPath`""
    }
    $process = Start-Process -FilePath $powershellPath -ArgumentList $arguments -Verb RunAs -Wait -PassThru
    exit $process.ExitCode
}

if (-not $DllPath) {
    # Prefer the DLL that is actually registered (installed copy may be versioned).
    $clsidKey = 'HKLM:\SOFTWARE\Classes\CLSID\{D2291A80-84D8-4641-9AB2-BDD1472C846B}\InprocServer32'
    try {
        $registered = (Get-ItemProperty -Path $clsidKey -ErrorAction Stop).'(default)'
        if ($registered -and (Test-Path -LiteralPath $registered -PathType Leaf)) {
            $DllPath = $registered
        }
    } catch {
    }

    if (-not $DllPath) {
        $installedDll = Join-Path (Join-Path $env:ProgramFiles 'NoneIME') 'NoneIME.dll'
        if (Test-Path -LiteralPath $installedDll -PathType Leaf) {
            $DllPath = $installedDll
        }
    }

    if (-not $DllPath) {
        $localDllPath = Join-Path $PSScriptRoot 'NoneIME.dll'
        $DllPath = if (Test-Path -LiteralPath $localDllPath -PathType Leaf) {
            $localDllPath
        } else {
            Join-Path $PSScriptRoot "bin\$Platform\$Configuration\NoneIME.dll"
        }
    }
}
$DllPath = [System.IO.Path]::GetFullPath($DllPath)

if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) {
    throw "IME DLL not found: $DllPath. Use the same -Configuration, -Platform, or -DllPath used during installation."
}

if ($Platform -eq 'x64') {
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'The x64 IME cannot be uninstalled on a 32-bit version of Windows.'
    }
    if ([Environment]::Is64BitProcess) {
        $regsvr32Path = Join-Path $env:WINDIR 'System32\regsvr32.exe'
    }
    else {
        $regsvr32Path = Join-Path $env:WINDIR 'Sysnative\regsvr32.exe'
    }
}
elseif ([Environment]::Is64BitOperatingSystem) {
    $regsvr32Path = Join-Path $env:WINDIR 'SysWOW64\regsvr32.exe'
}
else {
    $regsvr32Path = Join-Path $env:WINDIR 'System32\regsvr32.exe'
}

$regProcess = Start-Process -FilePath $regsvr32Path -ArgumentList '/s', '/u', "`"$DllPath`"" -Wait -PassThru
if ($regProcess.ExitCode -ne 0) {
    throw "IME unregistration failed with exit code $($regProcess.ExitCode). Try running PowerShell as administrator."
}

# Remove files copied into Program Files\NoneIME (if still loaded, they are left in place).
$installDir = [System.IO.Path]::GetFullPath((Join-Path $env:ProgramFiles 'NoneIME'))
$dllFull = $DllPath
if ($dllFull.StartsWith($installDir, [System.StringComparison]::OrdinalIgnoreCase)) {
    Get-ChildItem -LiteralPath $installDir -Filter 'NoneIME*.dll' -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath (Join-Path $installDir 'NoneIME.ini') -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $installDir -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Output 'Uninstalled None IME registration.'

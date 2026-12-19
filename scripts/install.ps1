# Installs RslPython on Windows:
#   irm https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.ps1 | iex
# RSLPYTHON_VERSION selects a release such as v0.2.0, RSLPYTHON_INSTALL_DIR selects the folder,
# RSLPYTHON_RELEASES replaces the address of the releases, for example with a mirror.

& {
    $ErrorActionPreference = 'Stop'
    # The progress bar makes downloads in Windows PowerShell many times slower.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $releases = if ($env:RSLPYTHON_RELEASES) {
        $env:RSLPYTHON_RELEASES
    } else {
        'https://github.com/Raasaal511/RslPython/releases'
    }
    $file = 'rslpython-x86_64-pc-windows-msvc.exe'
    $url = if ($env:RSLPYTHON_VERSION -and $env:RSLPYTHON_VERSION -ne 'latest') {
        "$releases/download/$env:RSLPYTHON_VERSION/$file"
    } else {
        "$releases/latest/download/$file"
    }
    $dir = if ($env:RSLPYTHON_INSTALL_DIR) {
        $env:RSLPYTHON_INSTALL_DIR
    } else {
        Join-Path $env:LOCALAPPDATA 'Programs\rslpython'
    }

    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $exe = Join-Path $dir 'rslpython.exe'
    # A failed download leaves the installed version as it was.
    Invoke-WebRequest -Uri $url -OutFile "$exe.new" -UseBasicParsing
    Move-Item -Force -Path "$exe.new" -Destination $exe

    # Read without expanding, so that entries like %USERPROFILE%\bin stay as they are.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    if (($path -split ';') -notcontains $dir) {
        $key.SetValue('Path', (@($path.TrimEnd(';'), $dir) -ne '') -join ';', 'ExpandString')
        # Changing any variable this way tells running programs about the new PATH.
        [Environment]::SetEnvironmentVariable('RSLPYTHON_INSTALLED', '1', 'User')
        [Environment]::SetEnvironmentVariable('RSLPYTHON_INSTALLED', $null, 'User')
    }
    $key.Close()
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }

    & $exe --version
    Write-Host "installed to $exe"
    Write-Host 'open a new terminal if the command is not found'
}

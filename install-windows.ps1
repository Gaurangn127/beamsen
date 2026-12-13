param([string]$Executable = (Join-Path $PSScriptRoot 'target\release\beamsen.exe'))

$ErrorActionPreference = 'Stop'
$source = Get-Item -LiteralPath $Executable
$directory = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs\Beamsen'
$destination = Join-Path $directory 'beamsen.exe'
$icon = Join-Path $directory 'beamsen.ico'
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'Beamsen.lnk'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($link)
if ((Test-Path -LiteralPath $link) -and $shortcut.TargetPath -ne $destination) {
    throw "An existing Beamsen shortcut points elsewhere: $link"
}
New-Item -ItemType Directory -Path $directory -Force | Out-Null
if ($source.FullName -ne $destination) {
    Copy-Item -LiteralPath $source.FullName -Destination $destination -Force
}
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'assets\beamsen.ico') -Destination $icon -Force
$shortcut.TargetPath = $destination
$shortcut.WorkingDirectory = $directory
$shortcut.Arguments = 'gui'
$shortcut.IconLocation = "$icon,0"
$shortcut.Description = 'Stream windows and displays to your phone'
$shortcut.Save()
Write-Output "Installed $destination"
Write-Output "Created $link"

# Run from any directory with Windows PowerShell 5.1 or PowerShell 7.
# Builds the current Rusterm release and a self-contained per-user x64 MSI.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = $PSScriptRoot

# Windows Installer automation exposes IDispatch, including in PowerShell 7.
function Invoke-MsiMethod($Object, [string]$Name, [object[]]$Arguments = @()) {
    for ($n=0; $n -lt $Arguments.Length; $n++) { $Arguments[$n] = $Arguments[$n].PSObject.BaseObject }
    $Object.GetType().InvokeMember($Name, 'InvokeMethod', $null, $Object, $Arguments)
}
function Get-MsiValue($Object, [string]$Name, [object[]]$Arguments = @()) {
    for ($n=0; $n -lt $Arguments.Length; $n++) { $Arguments[$n] = $Arguments[$n].PSObject.BaseObject }
    $Object.GetType().InvokeMember($Name, 'GetProperty', $null, $Object, $Arguments)
}
function Set-MsiValue($Object, [string]$Name, [object[]]$Arguments) {
    for ($n=0; $n -lt $Arguments.Length; $n++) { $Arguments[$n] = $Arguments[$n].PSObject.BaseObject }
    $Object.GetType().InvokeMember($Name, 'SetProperty', $null, $Object, $Arguments)
}
function Import-MsiTable($Table, $Columns, $Types, $PrimaryKey, [string[]]$Rows) {
    # Windows Installer's IDT format uses three header rows and tab-separated data.
    $lines = @($Columns, $Types, "$Table|$PrimaryKey") + $Rows
    $content = ($lines -replace '\|', [char]9) -join [Environment]::NewLine
    [IO.File]::WriteAllText((Join-Path $stage "$Table.idt"), $content + [Environment]::NewLine, [Text.Encoding]::ASCII)
    try { Invoke-MsiMethod $db Import @($stage, "$Table.idt") }
    catch { throw "Cannot import $Table. $_" }
}
function Add-MsiStream($Table, $Name, $File) {
    $sql = 'INSERT INTO {0}{1}{0} ({0}Name{0}, {0}Data{0}) VALUES (?, ?)' -f [char]96,$Table
    $view = Invoke-MsiMethod $db OpenView @($sql)
    $record = Invoke-MsiMethod $installer CreateRecord @(2)
    Set-MsiValue $record StringData @(1, $Name)
    Invoke-MsiMethod $record SetStream @(2, $File)
    Invoke-MsiMethod $view Execute @($record)
    Invoke-MsiMethod $view Close
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($record)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
}
function Test-MsiStream($Table, $Name, $File) {
    $sql = 'SELECT {0}Data{0} FROM {0}{1}{0} WHERE {0}Name{0} = ''{2}''' -f [char]96,$Table,$Name
    $view = Invoke-MsiMethod $db OpenView @($sql)
    Invoke-MsiMethod $view Execute
    $record = Invoke-MsiMethod $view Fetch
    if (!$record -or (Get-MsiValue $record DataSize @(1)) -ne (Get-Item -LiteralPath $File).Length) {
        throw "Invalid embedded stream $Name"
    }
    Invoke-MsiMethod $view Close
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($record)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
}

Push-Location -LiteralPath $root
try {
    $metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
    $pkg = $metadata.packages | Where-Object name -eq 'rusterm'
    $version = $pkg.version
    if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)$' -or [int]$Matches[1] -gt 255 -or [int]$Matches[2] -gt 255 -or [int]$Matches[3] -gt 65535) {
        throw "MSI requires a numeric version up to 255.255.65535. Found $version"
    }
    $buildDir = Join-Path $metadata.target_directory 'installer-build'
    $messages = cargo build --target-dir $buildDir --release --locked --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
    $events = $messages | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.reason -in 'compiler-artifact','build-script-executed' -and $_.package_id -eq $pkg.id }
    $exe = ($events | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'rusterm' -and $_.executable }).executable
    $out = ($events | Where-Object reason -eq 'build-script-executed').out_dir
    $icon = Join-Path $out 'rusterm_logo.ico'
    $bytes = [IO.File]::ReadAllBytes($exe)
    if ([BitConverter]::ToUInt16($bytes, [BitConverter]::ToInt32($bytes,60)+4) -ne 0x8664) { throw 'This installer requires an x64 Windows executable.' }
    $dest = Join-Path $metadata.target_directory 'installer'
    $stage = Join-Path $dest ([guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($stage)
    $msi = Join-Path $stage 'Rusterm.msi'
    $cab = Join-Path $stage 'payload.cab'
    $output = Join-Path $dest "Rusterm-$version-x64.msi"
    & makecab.exe /D CompressionType=MSZIP $exe $cab | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'MakeCab failed.' }
    $check = Join-Path $stage 'check.exe'
    & expand.exe $cab $check | Out-Null
    if ($LASTEXITCODE -ne 0 -or (Get-FileHash -LiteralPath $check).Hash -ne (Get-FileHash -LiteralPath $exe).Hash) { throw 'Cabinet verification failed.' }

    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = Invoke-MsiMethod $installer OpenDatabase @($msi, 3)
    $summary = Get-MsiValue $db SummaryInformation @(12)
    $package = ([guid]::NewGuid()).ToString('B').ToUpperInvariant()
    $product = ([guid]::NewGuid()).ToString('B').ToUpperInvariant()
    # Upgrade and component identities stay stable across releases.
    $upgrade = '{B4AC65E3-C952-4FB0-8BCD-37F2BEC7F073}'
    $properties = @{ 1=1252; 2='Installation Database'; 3='Rusterm'; 4='Rusterm'; 7='x64;1033'; 9=$package; 14=500; 15=10; 18='Rusterm MSI builder'; 19=2 }
    foreach ($id in $properties.Keys) { Set-MsiValue $summary Property @($id, $properties[$id]) }
    Invoke-MsiMethod $summary Persist

    Import-MsiTable Property 'Property|Value' 's72|l0' Property @(
        "ProductCode|$product", "ProductVersion|$version", "UpgradeCode|$upgrade",
        'ProductName|Rusterm', 'ProductLanguage|1033', 'Manufacturer|Rusterm',
        'ARPPRODUCTICON|Rusterm.ico', 'SecureCustomProperties|OLDPRODUCTS;NEWERPRODUCTS'
    )
    Import-MsiTable Directory 'Directory|Directory_Parent|DefaultDir' 's72|S72|l255' Directory @(
        'TARGETDIR||SourceDir','LocalAppDataFolder|TARGETDIR|.', 'Programs|LocalAppDataFolder|Programs',
        'INSTALLDIR|Programs|Rusterm','ProgramMenuFolder|TARGETDIR|.'
    )
    Import-MsiTable Component 'Component|ComponentId|Directory_|Attributes|Condition|KeyPath' 's72|S38|s72|i2|S255|S72' Component @(
        'Application|{B9F4618F-D8BC-4688-92E8-4D13D4C6DE64}|INSTALLDIR|260||InstallMarker'
    )
    Import-MsiTable Registry 'Registry|Root|Key|Name|Value|Component_' 's72|i2|l255|L255|L0|s72' Registry @(
        'InstallMarker|1|Software\Rusterm|InstallPath|[INSTALLDIR]|Application'
    )
    Import-MsiTable Feature 'Feature|Feature_Parent|Title|Description|Display|Level|Directory_|Attributes' 's38|S38|L64|L255|I2|i2|S72|i2' Feature @(
        'Main||Rusterm|SSH terminal manager|1|1|INSTALLDIR|0'
    )
    Import-MsiTable FeatureComponents 'Feature_|Component_' 's38|s72' 'Feature_|Component_' @('Main|Application')
    Import-MsiTable File 'File|Component_|FileName|FileSize|Version|Language|Attributes|Sequence' 's72|s72|l255|i4|S72|S20|I2|i2' File @(
        "rusterm.exe|Application|rusterm.exe|$($bytes.Length)|||512|1"
    )
    Import-MsiTable Media 'DiskId|LastSequence|DiskPrompt|Cabinet|VolumeLabel|Source' 'i2|i4|L64|S255|S32|S72' DiskId @(
        '1|1||#payload.cab||'
    )
    Import-MsiTable Shortcut 'Shortcut|Directory_|Name|Component_|Target|Arguments|Description|Hotkey|Icon_|IconIndex|ShowCmd|WkDir' 's72|s72|l128|s72|s72|S255|L255|I2|S72|I2|I2|S72' Shortcut @(
        'RustermStart|ProgramMenuFolder|Rusterm|Application|[#rusterm.exe]||Rusterm SSH terminal manager||||1|INSTALLDIR'
    )
    Import-MsiTable RemoveFile 'FileKey|Component_|FileName|DirProperty|InstallMode' 's72|s72|L255|s72|i2' FileKey @(
        'RemoveEmptyDir|Application||INSTALLDIR|2'
    )
    Import-MsiTable Upgrade 'UpgradeCode|VersionMin|VersionMax|Language|Attributes|Remove|ActionProperty' 's38|S20|S20|S255|i4|S255|s72' 'UpgradeCode|VersionMin|VersionMax|Language|Attributes' @(
        "$upgrade||$version||512||OLDPRODUCTS", "$upgrade|$version|||2||NEWERPRODUCTS"
    )
    Import-MsiTable LaunchCondition 'Condition|Description' 's255|l255' Condition @(
        'Installed OR NOT NEWERPRODUCTS|A newer version of Rusterm is already installed.'
    )
    $sequences = 'Action|Condition|Sequence'
    Import-MsiTable InstallUISequence $sequences 's72|S255|I2' Action @(
        'FindRelatedProducts||25','LaunchConditions||100','CostInitialize||800','FileCost||900','CostFinalize||1000','ExecuteAction||1300'
    )
    Import-MsiTable InstallExecuteSequence $sequences 's72|S255|I2' Action @(
        'FindRelatedProducts||25','LaunchConditions||100','CostInitialize||800','FileCost||900','CostFinalize||1000',
        'InstallValidate||1400','InstallInitialize||1500','RemoveExistingProducts|OLDPRODUCTS|1510',
        'ProcessComponents||1600','UnpublishFeatures||1800','RemoveRegistryValues||2600','RemoveShortcuts||3200',
        'RemoveFiles||3500','InstallFiles||4000','CreateShortcuts||4500','WriteRegistryValues||5000',
        'RegisterUser||6000','RegisterProduct||6100','PublishFeatures||6300','PublishProduct||6400','InstallFinalize||6600'
    )
    $sql = 'CREATE TABLE {0}Icon{0} ({0}Name{0} CHAR(72) NOT NULL, {0}Data{0} OBJECT NOT NULL PRIMARY KEY {0}Name{0})' -f [char]96
    $view = Invoke-MsiMethod $db OpenView @($sql)
    Invoke-MsiMethod $view Execute
    Invoke-MsiMethod $view Close
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
    Add-MsiStream '_Streams' 'payload.cab' $cab
    Add-MsiStream 'Icon' 'Rusterm.ico' $icon
    Invoke-MsiMethod $db Commit
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($summary)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($db)
    $view = $summary = $db = $null
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    $db = Invoke-MsiMethod $installer OpenDatabase @($msi, 0)
    Test-MsiStream '_Streams' 'payload.cab' $cab
    Test-MsiStream 'Icon' 'Rusterm.ico' $icon
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($db)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer)
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    Copy-Item -LiteralPath $msi -Destination $output -Force
    # Clean up only the files in this build's unique staging directory.
    foreach ($file in (Get-ChildItem -LiteralPath $stage -File)) {
        if ($file.Extension -eq '.idt' -or $file.Name -in 'check.exe', 'Rusterm.msi', 'payload.cab') {
            Remove-Item -LiteralPath $file.FullName
        }
    }
    [IO.Directory]::Delete($stage, $false)
    Write-Host "Verified installer: $output"
} finally {
    Pop-Location
}

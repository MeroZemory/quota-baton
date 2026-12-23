# Synthetic full-workflow smoke. No real registry, user PATH, or process mutation.
[CmdletBinding()]
param([string]$EvidenceDir = (Join-Path $PSScriptRoot '../.work/R17.1-evidence/upgrade/pwsh'))
$ErrorActionPreference = 'Stop'
# Resolve built-ins while the real process module lookup environment is intact.
foreach ($fixtureModuleName in @('Microsoft.PowerShell.Utility', 'Microsoft.PowerShell.Security', 'Microsoft.PowerShell.Management')) {
    $fixtureModuleManifest = [IO.Path]::Combine($PSHOME, 'Modules', $fixtureModuleName, ($fixtureModuleName + '.psd1'))
    Import-Module -Name $fixtureModuleManifest -ErrorAction Stop
}
Get-Command -Name @('Get-FileHash', 'Get-Acl', 'Set-Acl', 'Get-Item', 'Get-ChildItem') -ErrorAction Stop | Out-Null
$project = Split-Path $PSScriptRoot -Parent
$installer = Join-Path $project 'install.ps1'
$uninstaller = Join-Path $project 'uninstall.ps1'
$EvidenceDir = [IO.Path]::GetFullPath($EvidenceDir)
[void][IO.Directory]::CreateDirectory($EvidenceDir)
$fixture = Join-Path $project ('.work/installer-upgrade-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($fixture)
$saved = @{}
foreach ($name in @('USERPROFILE','LOCALAPPDATA','APPDATA','QB_HOME','PATH','PATHEXT','TEMP','TMP')) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
$receipts = New-Object 'System.Collections.Generic.List[object]'
$locked = $null
$junctions = New-Object 'System.Collections.Generic.List[string]'
Start-Transcript -LiteralPath (Join-Path $EvidenceDir 'transcript.txt') -Force | Out-Null
function Assert($condition, [string]$message) { if (-not $condition) { throw $message } }
function Contained([string]$path) {
    $absolute = [IO.Path]::GetFullPath($path)
    $prefix = [IO.Path]::GetFullPath($fixture).TrimEnd('\') + '\'
    Assert ($absolute.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) "Outside fixture: $path"
    return $absolute
}
function Case([string]$name, [scriptblock]$body) {
    try { & $body; $receipts.Add([pscustomobject]@{ name=$name; passed=$true }); Write-Host "PASS $name" }
    catch { $receipts.Add([pscustomobject]@{ name=$name; passed=$false; error=$_.Exception.Message }); throw }
}
function MockUserPath { return $scenario.UserPath }
function SetMockUserPath([string]$value) { $scenario.UserPath=$value; $scenario.Events.Add('user-path') }
function FindWireClaude {
    $extensions=if ($null -eq $env:PATHEXT) { '.COM;.EXE;.BAT;.CMD' } else { $env:PATHEXT }
    foreach ($directory in ($env:PATH -split ';')) {
        if ([string]::IsNullOrWhiteSpace($directory)) { continue }
        $directory=$directory.Trim('"')
        if (-not [IO.Path]::IsPathRooted($directory)) { continue }
        foreach ($extension in ($extensions -split ';')) {
            if ($extension -notmatch '^\.(COM|EXE|BAT|CMD)$') { continue }
            $candidate=Join-Path $directory ('claude'+$extension)
            if ([IO.File]::Exists($candidate)) { return [IO.Path]::GetFullPath($candidate) }
        }
    }
    return $null
}
function MockHealth {
    $core = @($scenario.Processes | Where-Object { $_.ExecutablePath -eq $scenario.Exe } | Select-Object -Last 1)
    if ($core.Count) { return [pscustomobject]@{ ok=$true; pid=$core[0].ProcessId; started_at=$core[0].CreationDate } }
}
function MockCli([string[]]$Arguments, [string]$Executable) {
    $global:LASTEXITCODE = 0
    $scenario.Events.Add('cli:' + ($Arguments -join ' '))
    if (($Arguments -join ' ') -eq 'serve --check') {
        [void](Contained $Executable)
        Assert ($Executable -ne $scenario.Exe) 'Preflight used the installed binary'
        Assert ([IO.File]::ReadAllText($Executable) -eq 'new:quota-baton.exe') 'Preflight did not use the staged new payload'
        Assert ($env:QB_HOME -ceq $scenario.CheckHome) 'Preflight did not receive the actual data home'
        Assert ([IO.Directory]::Exists($env:QB_HOME)) 'Fresh data home was not created before preflight'
        $acl = Get-Acl -LiteralPath $env:QB_HOME
        Assert ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -eq [Security.Principal.WindowsIdentity]::GetCurrent().User.Value) 'Migrated home owner is not the current process user'
        $trusted = @($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value, 'S-1-5-18', 'S-1-5-32-544')
        foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            Assert ($rule.AccessControlType -ne 'Allow' -or $rule.IdentityReference.Value -in $trusted) 'Unsafe ACL reached staged preflight'
        }
        # Model the read-only startup check's existing known directories too.
        # The installer may migrate the root; it must not bypass a child refusal.
        foreach ($name in @('accounts','state','logs')) {
            $child=Join-Path $env:QB_HOME $name
            if (-not (Test-Path -LiteralPath $child)) { continue }
            $item=Get-Item -LiteralPath $child -Force
            if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { $global:LASTEXITCODE=1; return 'unsafe existing startup directory' }
            $childAcl=Get-Acl -LiteralPath $child
            foreach ($rule in $childAcl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
                if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trusted) { $global:LASTEXITCODE=1; return 'untrusted existing startup directory ACL' }
            }
        }
        if ($scenario.Failure -eq 'preflight') { throw 'synthetic staged preflight refusal' }
        if ($scenario.Failure -eq 'unsupported-check') { $global:LASTEXITCODE=2; return "error: unexpected argument '--check' found" }
    }
    if ($Arguments[0] -eq 'wire') {
        Assert ([IO.File]::Exists((Join-Path $env:APPDATA 'npm/codex.cmd'))) 'Fixed Codex wire target is missing'
        $claude=FindWireClaude
        Assert ([string]::Equals($claude,$scenario.Targets.claude,[StringComparison]::OrdinalIgnoreCase)) "Wire environment resolves wrong Claude target: $claude"
        if ($scenario.Failure -eq 'wire' -and $Arguments -contains '--apply') { throw 'synthetic wire apply failure' }
    }
    if ($scenario.Failure -eq 'late' -and $Arguments[0] -eq 'accounts') { throw 'synthetic late setup failure' }
    if ($Arguments[0] -eq 'accounts') { return @('id' + "`tprovider`temail", 'cx-1' + "`tcodex`tfixture@example.test", 'cl-1' + "`tclaude`tfixture@example.test") }
}
function CopyFixturePayload([string]$source, [string]$destination) {
    [void](Contained $source); [void](Contained $destination)
    if ($scenario.Failure -eq 'swap' -and $destination.EndsWith('quota-baton-tray.exe')) { throw 'synthetic tray copy failure' }
    if ($scenario.Failure -eq 'swap-app' -and $destination.EndsWith('quota-baton-app.exe')) { throw 'synthetic app copy failure' }
    [IO.File]::Copy($source, $destination)
}
function Get-CimInstance {
    param($ClassName, $Filter)
    if ($Filter -match '^ProcessId = (\d+)$') { return @($scenario.Processes | Where-Object { $_.ProcessId -eq [int]$Matches[1] }) }
    Assert ($ClassName -eq 'Win32_Process') 'Unexpected CIM class'
    return @($scenario.Processes.ToArray())
}
function Start-Process {
    param($FilePath, $ArgumentList, [switch]$PassThru, $WindowStyle)
    [void](Contained $FilePath)
    Assert ($WindowStyle -eq 'Hidden') 'Process start was not hidden'
    Assert ((Split-Path $FilePath -Leaf) -match '^quota-baton(?:-tray)?\.exe(?:\.old-\d{21})?$') 'Unexpected synthetic process executable'
    if ($ArgumentList -contains '--takeover') { Assert ($scenario.Events.Contains('cli:serve --check')) 'Takeover preceded staged preflight' }
    $scenario.NextPid++
    $id = $scenario.NextPid
    $record = [pscustomobject]@{ ProcessId=$id; ExecutablePath=$FilePath; CreationDate=('2030-01-01T00:00:' + $id); Id=$id; HasExited=$false }
    $record | Add-Member -MemberType ScriptMethod -Name WaitForExit -Value { param($milliseconds) return $false }
    $scenario.Processes.Add($record)
    $scenario.Events.Add('start:' + (Split-Path $FilePath -Leaf))
    return $record
}
function Stop-Process {
    param($Id, [switch]$Force)
    $found = @($scenario.Processes | Where-Object { $_.ProcessId -eq $Id })
    Assert ($found.Count -eq 1 -and $Id -ne 999) 'Unexpected process stop'
    [void](Contained $found[0].ExecutablePath)
    $scenario.Events.Add('stop:' + (Split-Path $found[0].ExecutablePath -Leaf))
    [void]$scenario.Processes.Remove($found[0])
}
function Get-Process { param($Id, $ErrorAction) return $null }
function Wait-Process { param([Parameter(ValueFromPipeline=$true)]$InputObject, $Timeout) process {} }
function Start-Sleep { throw 'Unexpected readiness wait in synthetic workflow' }
function Read-Host { throw 'Unexpected prompt' }
function Invoke-RestMethod { throw 'Unexpected network request' }
function Invoke-WebRequest { throw 'Unexpected download' }
function Set-Acl {
    [CmdletBinding()]
    param($LiteralPath, $AclObject)
    [void](Contained $LiteralPath)
    if ($scenario -and $scenario.Failure -eq 'acl') { throw 'synthetic ACL apply failure' }
    Microsoft.PowerShell.Security\Set-Acl -LiteralPath $LiteralPath -AclObject $AclObject -ErrorAction Stop
}

function Invoke-FixtureScript([string]$path, [hashtable]$parameters, [switch]$PlainIex, [bool]$IexWhatIf=$false) {
    $text = [IO.File]::ReadAllText($path)
    $tokens=$null; $errors=$null
    $ast = [Management.Automation.Language.Parser]::ParseInput($text, [ref]$tokens, [ref]$errors)
    Assert ($errors.Count -eq 0) 'Script parse failed before AST substitution'
    $edits = New-Object 'System.Collections.Generic.List[object]'
    if ($PlainIex) {
        # IEX has no argument binding: substitute fixture parameter defaults only.
        # Keep the complete CmdletBinding/param source and the real workflow.
        foreach ($parameter in $ast.ParamBlock.Parameters) {
            $name=$parameter.Name.VariablePath.UserPath
            if (-not $parameters.ContainsKey($name)) { continue }
            $value='$__iexFixtureParameters[''' + $name + ''']'
            if ($parameter.DefaultValue) {
                $edits.Add([pscustomobject]@{Start=$parameter.DefaultValue.Extent.StartOffset;End=$parameter.DefaultValue.Extent.EndOffset;Text=$value})
            } else {
                $edits.Add([pscustomobject]@{Start=$parameter.Extent.StartOffset;End=$parameter.Extent.EndOffset;Text=($parameter.Extent.Text+' = '+$value)})
            }
        }
        $assertNull="`nif (`$null -ne `$PSCmdlet) { throw 'IEX unexpectedly inherited PSCmdlet' }; `$scenario.Events.Add('plain-iex-null')`n"
        $edits.Add([pscustomobject]@{Start=$ast.ParamBlock.Extent.EndOffset;End=$ast.ParamBlock.Extent.EndOffset;Text=$assertNull})
    }
    foreach ($definition in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in @('ReadHealth','SetPrivateDataHomeAcl') }, $true)) {
        if ($definition.Name -eq 'ReadHealth') {
            $replacement = 'function ReadHealth { MockHealth }'
            $edits.Add([pscustomobject]@{ Start=$definition.Extent.StartOffset; End=$definition.Extent.EndOffset; Text=$replacement })
        } else {
            # Keep the real native setter body; inject only fixture containment
            # and the existing deterministic ACL failure at its checked boundary.
            $entry = $definition.Body.Extent.StartOffset + 1
            $guard = "`n[void](Contained `$dataHome); if (`$scenario.Failure -eq 'acl') { throw 'synthetic ACL apply failure' }`n"
            $edits.Add([pscustomobject]@{ Start=$entry; End=$entry; Text=$guard })
        }
    }
    foreach ($node in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.InvokeMemberExpressionAst] -or $n -is [Management.Automation.Language.CommandAst] }, $true)) {
        if (@($edits | Where-Object { $node.Extent.StartOffset -ge $_.Start -and $node.Extent.EndOffset -le $_.End }).Count) { continue }
        $replacement=$null
        if ($node -is [Management.Automation.Language.InvokeMemberExpressionAst]) {
            $expression=$node.Expression.Extent.Text
            $member=$node.Member.Extent.Text
            if ($expression -eq '[Environment]' -and $node.Extent.Text -match '[''"]User[''"]') {
                if ($member -eq 'GetEnvironmentVariable') { $replacement='(MockUserPath)' }
                elseif ($member -eq 'SetEnvironmentVariable') { $replacement='(SetMockUserPath ' + $node.Arguments[1].Extent.Text + ')' }
            }
            if ($expression -eq '[IO.File]' -and $member -eq 'Copy' -and $node.Arguments[0].Extent.Text -eq '$staged') { $replacement='(CopyFixturePayload $staged $destination)' }
        } elseif ($node.InvocationOperator -eq 'Ampersand' -and $node.CommandElements[0].Extent.Text -eq '$exe') {
            if ($node.Extent.Text -match 'unwire --apply') { $replacement="MockCli @('unwire','--apply')" }
            elseif ($node.Extent.Text -match '@Arguments') { $replacement='MockCli $Arguments $exe' }
            else { throw ('Unexpected direct native invocation: ' + $node.Extent.Text) }
        }
        if ($null -ne $replacement) { $edits.Add([pscustomobject]@{ Start=$node.Extent.StartOffset; End=$node.Extent.EndOffset; Text=$replacement }) }
    }
    foreach ($edit in @($edits | Sort-Object Start -Descending)) { $text=$text.Remove($edit.Start, $edit.End-$edit.Start).Insert($edit.Start, $edit.Text) }
    Assert ($text -notmatch '\[Environment\]::(?:Get|Set)EnvironmentVariable\([^\r\n]*[''\"]User[''\"]') 'Unmocked user PATH access'
    $scenario.Events.Add('invoke:' + (Split-Path $path -Leaf))
    if ($PlainIex) {
        $__iexFixtureParameters=$parameters
        $PSCmdlet=$null
        $WhatIfPreference=$IexWhatIf
        Invoke-Expression $text
    } else {
        & ([scriptblock]::Create($text)) @parameters
    }
}

function New-Scenario([string]$name, [string]$failure='') {
    $directory=Join-Path $fixture $name
    [void][IO.Directory]::CreateDirectory($directory)
    foreach ($name in @('quota-baton.exe','quota-baton-tray.exe','quota-baton-app.exe')) { [IO.File]::WriteAllText((Join-Path $directory $name), 'old:' + $name) }
    $checkHome = if ($env:QB_HOME) { $env:QB_HOME } else { Join-Path $env:LOCALAPPDATA 'quota-baton' }
    $state=[pscustomobject]@{ Install=$directory; Exe=(Join-Path $directory 'quota-baton.exe'); Tray=(Join-Path $directory 'quota-baton-tray.exe'); App=(Join-Path $directory 'quota-baton-app.exe'); CheckHome=([IO.Path]::GetFullPath($checkHome)); Failure=$failure; UserPath='C:\synthetic-unrelated'; Targets=$realTargets; InputPath=$env:PATH; InputPathExt=$env:PATHEXT; InputPathExtPresent=(Test-Path Env:PATHEXT); LockedPath=$null; LockHandle=$null; LockReleased=$false; NextPid=100; Events=(New-Object 'System.Collections.Generic.List[string]'); Processes=(New-Object 'System.Collections.Generic.List[object]') }
    $state.Processes.Add([pscustomobject]@{ ProcessId=10; ExecutablePath=$state.Exe; CreationDate='old-core' })
    $state.Processes.Add([pscustomobject]@{ ProcessId=11; ExecutablePath=$state.Tray; CreationDate='old-tray' })
    $state.Processes.Add([pscustomobject]@{ ProcessId=999; ExecutablePath='C:\unrelated\quota-baton.exe'; CreationDate='unrelated' })
    return $state
}
function InheritedAclFixture([string]$name) {
    $parent = Join-Path $fixture $name
    [void](Contained $parent)
    [void][IO.Directory]::CreateDirectory($parent)
    $owner = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $extra = 'S-1-5-21-111111111-222222222-333333333-1107'
    # Fixture setup changes Access only. Passing a loaded owner/group descriptor
    # to Set-Acl can request unauthorized writes to otherwise unchanged sections.
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm(('D:P(A;OICI;FA;;;' + $owner + ')(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;' + $extra + ')'), [Security.AccessControl.AccessControlSections]::Access)
    Set-Acl -LiteralPath $parent -AclObject $acl
    $dataHome = Join-Path $parent 'home'
    [void][IO.Directory]::CreateDirectory($dataHome)
    [IO.File]::WriteAllText((Join-Path $dataHome 'keep.txt'), 'synthetic-account-data')
    $inherited = Get-Acl -LiteralPath $dataHome
    Assert (@($inherited.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | Where-Object { $_.IsInherited -and $_.IdentityReference.Value -eq $extra }).Count -eq 1) 'Extra fixture principal was not inherited'
    return $dataHome
}
try {
    $env:USERPROFILE=Join-Path $fixture 'profile'
    $env:LOCALAPPDATA=Join-Path $env:USERPROFILE 'AppData/Local'
    $env:APPDATA=Join-Path $env:USERPROFILE 'AppData/Roaming'
    $env:QB_HOME=Join-Path $env:LOCALAPPDATA 'quota-baton'
    $env:TEMP=Join-Path $fixture 'scratch'; $env:TMP=$env:TEMP
    foreach ($directory in @($env:QB_HOME,$env:APPDATA,$env:TEMP)) { [void][IO.Directory]::CreateDirectory($directory) }
    [IO.File]::WriteAllText((Join-Path $env:QB_HOME 'keep.txt'),'synthetic-account-data')
    $herdrBin=Join-Path $env:APPDATA 'herdr/bin'
    $npmBin=Join-Path $env:APPDATA 'npm'
    $nativeBin=Join-Path $env:USERPROFILE '.local/bin'
    foreach ($directory in @($herdrBin,$npmBin,$nativeBin)) { [void][IO.Directory]::CreateDirectory($directory) }
    $realTargets=@{codex=(Join-Path $npmBin 'codex.cmd'); claude=(Join-Path $nativeBin 'claude.exe')}
    [IO.File]::WriteAllText($realTargets.codex,'@echo off' + "`r`nexit /b 97`r`n")
    [IO.File]::WriteAllText($realTargets.claude,'NONEXECUTABLE native client sentinel')
    [IO.File]::WriteAllText((Join-Path $nativeBin 'claude.com'),'NONEXECUTABLE wrong extension sentinel')
    foreach ($provider in @('codex','claude')) {
        [IO.File]::WriteAllText((Join-Path $herdrBin ($provider+'.ps1')), 'throw "Herdr wrapper must never execute"')
        [IO.File]::WriteAllText((Join-Path $herdrBin ($provider+'.cmd')), '@echo off' + "`r`nexit /b 97`r`n")
    }
    $env:PATH=$herdrBin+';'+$npmBin
    $payload=Join-Path $fixture 'payload'; [void][IO.Directory]::CreateDirectory($payload)
    foreach ($name in @('quota-baton.exe','quota-baton-tray.exe','quota-baton-app.exe')) { [IO.File]::WriteAllText((Join-Path $payload $name),'new:'+$name) }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip=Join-Path $fixture 'release.zip'; [IO.Compression.ZipFile]::CreateFromDirectory($payload,$zip)
    [IO.File]::WriteAllText(($zip+'.sha256'),(Get-FileHash -LiteralPath $zip).Hash)
    Case 'safe-client-refuses-ancestor-junction-to-unsafe-canonical-directory' {
        $tokens=$null; $errors=$null
        $ast=[Management.Automation.Language.Parser]::ParseFile($installer,[ref]$tokens,[ref]$errors)
        $definition=$ast.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'SafeClientFile'},$true)
        . ([scriptblock]::Create($definition.Extent.Text))
        $target=Join-Path $fixture 'unsafe&canonical'
        $alias=Join-Path $fixture 'safe-alias'
        [void](Contained $target); [void](Contained $alias)
        [void][IO.Directory]::CreateDirectory($target)
        [IO.File]::WriteAllText((Join-Path $target 'claude.exe'),'NONEXECUTABLE junction sentinel')
        New-Item -ItemType Junction -Path $alias -Target $target | Out-Null
        $junctions.Add($alias)
        Assert ($null -eq (SafeClientFile (Join-Path $alias 'claude.exe'))) 'Safe alias to reparse ancestor was accepted'
        [IO.Directory]::Delete($alias)
        [void]$junctions.Remove($alias)
        Assert (Test-Path -LiteralPath (Join-Path $target 'claude.exe')) 'Removing test junction traversed its target'
        $semicolon=Join-Path $fixture 'unsafe;path'
        [void][IO.Directory]::CreateDirectory($semicolon)
        [IO.File]::WriteAllText((Join-Path $semicolon 'claude.exe'),'NONEXECUTABLE semicolon sentinel')
        Assert ($null -eq (SafeClientFile (Join-Path $semicolon 'claude.exe'))) 'Semicolon client directory accepted for scoped PATH'
    }
    Case 'quoted-semicolon-path-never-fabricates-client-directory' {
        $tokens=$null; $errors=$null
        $ast=[Management.Automation.Language.Parser]::ParseFile($installer,[ref]$tokens,[ref]$errors)
        foreach ($name in @('SafeClientFile','ClientPathDirectories','ResolveClient')) {
            $definition=$ast.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name},$true)
            . ([scriptblock]::Create($definition.Extent.Text))
        }
        $savedFixturePath=$env:PATH
        $savedFixtureExt=$env:PATHEXT
        $nativeHidden=$realTargets.claude+'.hidden'
        $fragment=Join-Path $fixture 'Tools'
        $official=Join-Path $fixture 'Official'
        foreach ($directory in @($fragment,$official)) { [void][IO.Directory]::CreateDirectory($directory); [IO.File]::WriteAllText((Join-Path $directory 'claude.exe'),'NONEXECUTABLE PATH parser sentinel') }
        try {
            [IO.File]::Move($realTargets.claude,$nativeHidden)
            $env:PATH='"'+$fragment+';Legacy";'+$official
            $env:PATHEXT='.EXE;.CMD'
            $resolved=ResolveClient 'claude'
            Assert ($resolved.Path -eq (Join-Path $official 'claude.exe')) 'Quoted semicolon PATH fabricated a directory fragment instead of selecting official fallback'
        } finally {
            if ([IO.File]::Exists($nativeHidden)) { [IO.File]::Move($nativeHidden,$realTargets.claude) }
            $env:PATH=$savedFixturePath; $env:PATHEXT=$savedFixtureExt
        }
    }
    Case 'codex-explicit-launcher-source-policy-unchanged' {
        $source=[IO.File]::ReadAllText((Join-Path $project 'crates/quota-baton/src/launcher_script.rs'))
        Assert ($source.Contains('launch-client --client codex --command') -and $source.Contains('%APPDATA%\\npm\\codex.cmd')) 'Codex explicit npm target source policy changed'
        Write-Host 'Source-policy check only: launcher generation and Rust wire were not executed.'
    }
    Case 'inherited-extra-sid-migrates-with-backup-before-preflight-refusal-and-no-swap' {
        $scenario=New-Scenario 'acl-preflight-refusal' 'preflight'
        $previousHome=$env:QB_HOME
        try {
            $env:QB_HOME=InheritedAclFixture 'inherited-sandbox-parent'
            $scenario.CheckHome=[IO.Path]::GetFullPath($env:QB_HOME)
            $original=(Get-Acl -LiteralPath $env:QB_HOME).GetSecurityDescriptorSddlForm([Security.AccessControl.AccessControlSections]::All)
            $messages=New-Object 'System.Collections.Generic.List[string]'
            $failed=$false
            try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} 6>&1 | ForEach-Object { $messages.Add($_.ToString()) } }
            catch { $failed=$_.Exception.Message -match 'synthetic staged preflight refusal' }
            Assert $failed 'Staged refusal was not propagated'
            $backup=@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'install.log.data-dir-acl-before-*.sddl')
            Assert ($backup.Count -eq 1) 'Original SDDL backup missing or duplicated'
            Assert ([IO.File]::ReadAllText($backup[0].FullName) -ceq $original) 'Original SDDL was not preserved exactly'
            Assert (($messages -join "`n") -match 'Migrated data home ACL') 'ACL migration was silent'
            $acl=Get-Acl -LiteralPath $env:QB_HOME
            Assert $acl.AreAccessRulesProtected 'Migrated ACL still inherits'
            $trusted=@($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value,'S-1-5-18','S-1-5-32-544')
            $rules=@($acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
            Assert ($rules.Count -eq 3) 'Protected ACL does not have the three trusted grants'
            foreach ($rule in $rules) {
                Assert (-not $rule.IsInherited -and $rule.IdentityReference.Value -in $trusted) 'Inherited sandbox grant survived migration'
                Assert ($rule.FileSystemRights -eq [Security.AccessControl.FileSystemRights]::FullControl -and [int]$rule.InheritanceFlags -eq 3) 'Trusted grant lacks inheritable FullControl'
            }
            Assert ([IO.File]::ReadAllText($scenario.Exe) -eq 'old:quota-baton.exe') 'Preflight refusal changed old core'
            Assert ([IO.File]::ReadAllText($scenario.Tray) -eq 'old:quota-baton-tray.exe') 'Preflight refusal changed old tray'
            Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter '*.old-*').Count -eq 0) 'Preflight ran after binary rename'
            Assert (@($scenario.Processes | Where-Object { $_.ProcessId -in @(10,11,999) }).Count -eq 3) 'Preflight refusal changed running processes'
            Assert (@($scenario.Events | Where-Object { $_ -match '^(start:|stop:|user-path)' }).Count -eq 0) 'Preflight refusal performed setup side effects'
            Assert ($env:QB_HOME -ceq $scenario.CheckHome) 'Failed preflight leaked QB_HOME'
        } finally { $env:QB_HOME=$previousHome }
    }
    Case 'old-public-release-without-check-flag-refuses-before-any-swap-or-stop' {
        $scenario=New-Scenario 'unsupported-public-check' 'unsupported-check'
        $failed=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} }
        catch { $failed=$_.Exception.Message -match 'compatible release binary supporting serve --check' }
        Assert $failed 'Unsupported public release did not give a compatibility failure'
        Assert ($scenario.Events.Contains('cli:serve --check')) 'Unsupported check was silently skipped'
        Assert ([IO.File]::ReadAllText($scenario.Exe) -eq 'old:quota-baton.exe') 'Unsupported check replaced old core'
        Assert ([IO.File]::ReadAllText($scenario.Tray) -eq 'old:quota-baton-tray.exe') 'Unsupported check replaced old tray'
        Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter '*.old-*').Count -eq 0) 'Unsupported check ran after binary rename'
        Assert (@($scenario.Events | Where-Object { $_ -match '^(start:|stop:|user-path)' }).Count -eq 0) 'Unsupported check changed processes or user PATH'
        Assert (@($scenario.Processes | Where-Object { $_.ProcessId -eq 10 }).Count -eq 1) 'Old core did not continue after compatibility refusal'
    }
    Case 'private-home-with-untrusted-existing-state-fails-check-before-swap' {
        $scenario=New-Scenario 'unsafe-existing-state'
        $previousHome=$env:QB_HOME
        try {
            $env:QB_HOME=Join-Path $fixture 'private-root-loose-state'
            [void][IO.Directory]::CreateDirectory($env:QB_HOME)
            $scenario.CheckHome=[IO.Path]::GetFullPath($env:QB_HOME)
            $owner=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
            $acl=New-Object Security.AccessControl.DirectorySecurity
            $acl.SetSecurityDescriptorSddlForm(('D:P(A;OICI;FA;;;' + $owner + ')(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)'),[Security.AccessControl.AccessControlSections]::Access)
            Set-Acl -LiteralPath $env:QB_HOME -AclObject $acl
            $state=Join-Path $env:QB_HOME 'state'
            [void][IO.Directory]::CreateDirectory($state)
            $acl=New-Object Security.AccessControl.DirectorySecurity
            $acl.SetSecurityDescriptorSddlForm(('D:P(A;OICI;FA;;;' + $owner + ')(A;OICI;FR;;;S-1-5-21-111111111-222222222-333333333-1107)'),[Security.AccessControl.AccessControlSections]::Access)
            Set-Acl -LiteralPath $state -AclObject $acl
            $original=(Get-Acl -LiteralPath $state).Sddl
            $failed=$false
            try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} }
            catch { $failed=$_.Exception.Message -match 'Staged startup check failed before binary replacement' }
            Assert $failed 'Existing untrusted child bypassed staged preflight'
            Assert ((Get-Acl -LiteralPath $state).Sddl -ceq $original) 'Installer repaired an existing startup child directly'
            Assert ([IO.File]::ReadAllText($scenario.Exe) -eq 'old:quota-baton.exe') 'Child check refusal changed old core'
            Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter '*.old-*').Count -eq 0) 'Child check refusal followed rename'
            Assert (@($scenario.Events | Where-Object { $_ -match '^(start:|stop:|user-path)' }).Count -eq 0) 'Child check refusal changed live setup'
        } finally { $env:QB_HOME=$previousHome }
    }
    Case 'acl-apply-failure-keeps-backup-and-old-core-before-any-preflight' {
        $scenario=New-Scenario 'acl-apply-refusal'
        $previousHome=$env:QB_HOME
        try {
            $env:QB_HOME=InheritedAclFixture 'acl-failure-parent'
            $scenario.CheckHome=[IO.Path]::GetFullPath($env:QB_HOME)
            $original=(Get-Acl -LiteralPath $env:QB_HOME).Sddl
            $scenario.Failure='acl'
            $failed=$false
            try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} }
            catch { $failed=$_.Exception.Message -match 'synthetic ACL apply failure' }
            Assert $failed 'ACL application failure was ignored'
            Assert ((Get-Acl -LiteralPath $env:QB_HOME).Sddl -ceq $original) 'Failed ACL application modified the home'
            Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'install.log.data-dir-acl-before-*.sddl').Count -eq 1) 'Failed migration lost its SDDL backup'
            Assert (-not $scenario.Events.Contains('cli:serve --check')) 'Preflight ran after failed ACL preparation'
            Assert ([IO.File]::ReadAllText($scenario.Exe) -eq 'old:quota-baton.exe') 'ACL failure changed old core'
            Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter '*.old-*').Count -eq 0) 'ACL failure followed a binary rename'
            Assert (@($scenario.Processes | Where-Object { $_.ProcessId -eq 10 }).Count -eq 1) 'ACL failure changed old core process'
        } finally { $env:QB_HOME=$previousHome; $scenario.Failure='' }
    }
    Case 'fresh-install-protects-empty-home-before-check-without-starting-core' {
        $scenario=New-Scenario 'fresh-protected-home'
        $scenario.Processes.Clear()
        $previousHome=$env:QB_HOME
        try {
            $env:QB_HOME=Join-Path $fixture 'fresh-empty-data-home'
            $scenario.CheckHome=[IO.Path]::GetFullPath($env:QB_HOME)
            Assert (-not (Test-Path -LiteralPath $env:QB_HOME)) 'Fresh-home precondition failed'
            Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en';NoStart=$true}
            Assert ($scenario.Events.Contains('cli:serve --check')) 'Fresh install omitted staged preflight'
            Assert ((Get-Acl -LiteralPath $env:QB_HOME).AreAccessRulesProtected) 'Fresh home ACL is not protected'
            Assert (@(Get-ChildItem -LiteralPath $env:QB_HOME -Force).Count -eq 0) 'Check or fixture created startup state'
            Assert (@($scenario.Events | Where-Object { $_ -match '^(start:|stop:)' }).Count -eq 0) 'NoStart fresh preflight started a process'
            Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'install.log.data-dir-acl-before-*.sddl').Count -eq 0) 'Fresh install backed up a nonexistent original home'
        } finally { $env:QB_HOME=$previousHome }
    }
    Case 'acl-migration-refuses-junctions-without-changing-target' {
        $scenario=New-Scenario 'acl-junction-refusal'
        $previousHome=$env:QB_HOME
        try {
            $env:QB_HOME=InheritedAclFixture 'junction-parent'
            $scenario.CheckHome=[IO.Path]::GetFullPath($env:QB_HOME)
            $target=Join-Path $fixture 'outside-data-home'
            [void][IO.Directory]::CreateDirectory($target)
            $original=(Get-Acl -LiteralPath $env:QB_HOME).Sddl
            $targetAcl=(Get-Acl -LiteralPath $target).Sddl
            $alias=Join-Path $env:QB_HOME 'alias'
            New-Item -ItemType Junction -Path $alias -Target $target | Out-Null
            $junctions.Add($alias)
            $failed=$false
            try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} }
            catch { $failed=$_.Exception.Message -match 'reparse entry' }
            Assert $failed 'Data-home junction was followed during migration'
            Assert ((Get-Acl -LiteralPath $target).Sddl -ceq $targetAcl) 'ACL migration repaired outside the data home'
            Assert ((Get-Acl -LiteralPath $env:QB_HOME).Sddl -ceq $original) 'Reparse refusal modified the root ACL'
            Assert (-not $scenario.Events.Contains('cli:serve --check')) 'Unsafe tree reached preflight'
            Assert ([IO.File]::ReadAllText($scenario.Exe) -eq 'old:quota-baton.exe') 'Reparse refusal changed the core'
            [IO.Directory]::Delete($alias)
            [void]$junctions.Remove($alias)
        } finally { $env:QB_HOME=$previousHome }
    }
    Case 'upgrade-mixed-legacy-retention-keeps-equal-key-newest-pair-and-skips-locked-legacy' {
        $scenario=New-Scenario 'successful'
        $oldest='20000101-000000'; $middle='200101010000000000000'; $staleLegacy='20020101-000000'
        foreach ($generation in @($oldest,$middle,$staleLegacy)) { foreach ($name in @('quota-baton.exe','quota-baton-tray.exe')) { [IO.File]::WriteAllText((Join-Path $scenario.Install ($name+'.old-'+$generation)),'old rollback') } }
        # Deliberately newer than the install clock: these differently formatted
        # halves denote the same generation and must remain a complete pair.
        $newestCore=Join-Path $scenario.Install 'quota-baton.exe.old-20990101-000000'
        $newestTray=Join-Path $scenario.Install 'quota-baton-tray.exe.old-209901010000000000000'
        foreach ($path in @($newestCore,$newestTray)) { [IO.File]::WriteAllText($path,'newest mixed-format rollback') }
        $lockedPath=Join-Path $scenario.Install ('quota-baton.exe.old-'+$oldest)
        $script:locked=[IO.File]::Open($lockedPath,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::None)
        $deleteRefused=$false
        try { [IO.File]::Delete($lockedPath) } catch { $deleteRefused=$true }
        Assert $deleteRefused 'Fixture rollback file is not genuinely locked'
        $output=(Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} 6>&1 | Out-String -Width 4096)
        Assert ($output -match 'in use.*next time') 'Locked rollback skip message missing'
        Assert (Test-Path -LiteralPath $lockedPath) 'Locked rollback removed'
        Assert (-not (Test-Path -LiteralPath (Join-Path $scenario.Install ('quota-baton-tray.exe.old-'+$oldest)))) 'Deletable mate was not removed'
        Assert (@(Get-ChildItem -LiteralPath $scenario.Install -File | Where-Object { $_.Name.EndsWith($middle) }).Count -eq 0) 'Other deletable generation retained'
        Assert (@(Get-ChildItem -LiteralPath $scenario.Install -File | Where-Object { $_.Name.EndsWith($staleLegacy) }).Count -eq 0) 'Deletable stale legacy generation retained'
        $remaining=@(Get-ChildItem -LiteralPath $scenario.Install -File | Where-Object { $_.Name -match '\.old-(?:\d{21}|\d{8}-\d{6})$' -and $_.FullName -ne $lockedPath })
        Assert ($remaining.Count -eq 2) 'Newest rollback pair not retained'
        Assert (Test-Path -LiteralPath $newestCore) 'Newest legacy core half was deleted'
        Assert (Test-Path -LiteralPath $newestTray) 'Equivalent newest modern tray half was deleted'
        Assert ($scenario.Events.Contains('cli:status')) 'Retention prevented final setup status'
        Assert ($env:PATH -ceq $scenario.InputPath) 'Parent process PATH was not restored after wire'
        Assert ($output -match [regex]::Escape($realTargets.codex) -and $output -match [regex]::Escape($realTargets.claude)) 'Detection did not report real targets'
        Assert ($output -match 'herdr') 'Wrapper annotation missing'
        Assert (@($scenario.Processes | Where-Object { $_.ExecutablePath -eq $scenario.Tray }).Count -eq 1) 'Upgrade left no tray'
        $locked.Dispose(); $script:locked=$null
        $legacyTray=Join-Path $scenario.Install 'quota-baton-tray.exe.old-20020101-000000'
        [IO.File]::WriteAllText($legacyTray,'synthetic draining legacy tray')
        $scenario.Processes.Add([pscustomobject]@{ProcessId=12;ExecutablePath=$newestCore;CreationDate='legacy-core'})
        $scenario.Processes.Add([pscustomobject]@{ProcessId=13;ExecutablePath=$legacyTray;CreationDate='legacy-tray'})
        $scenario.Processes.Add([pscustomobject]@{ProcessId=14;ExecutablePath=$newestTray;CreationDate='modern-tray'})
        Invoke-FixtureScript $uninstaller @{InstallDir=$scenario.Install;Lang='en'}
        Assert (@($scenario.Processes | Where-Object { $_.ProcessId -in @(12,13,14) }).Count -eq 0) 'Uninstall missed an exact owned legacy/modern rollback process'
        Assert (-not (Test-Path -LiteralPath $scenario.Install)) 'Mock uninstall did not remove fixture install'
        Assert (Test-Path -LiteralPath (Join-Path $env:QB_HOME 'keep.txt')) 'Uninstall removed kept account data'
        Assert ($scenario.Events.Contains('cli:unwire --apply')) 'Unwire was not requested'
        Assert (@($scenario.Processes | Where-Object { $_.ProcessId -eq 999 }).Count -eq 1) 'Unrelated process changed'
    }
    Case 'uninstall-under-unowned-lock-refuses-without-false-complete-or-data-loss' {
        $scenario=New-Scenario 'locked-uninstall'
        $lockedPath=Join-Path $scenario.Install 'quota-baton.exe.old-200001010000000000000'
        [IO.File]::WriteAllText($lockedPath,'unowned locked rollback')
        $script:locked=[IO.File]::Open($lockedPath,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::None)
        $messages=New-Object 'System.Collections.Generic.List[string]'
        $failed=$false
        try {
            Invoke-FixtureScript $uninstaller @{InstallDir=$scenario.Install;Lang='en'} 6>&1 3>&1 |
                ForEach-Object { $messages.Add($_.ToString()) }
        } catch { $failed=$true; $messages.Add($_.Exception.Message) }
        Assert $failed 'Locked uninstall unexpectedly reported success'
        Assert (Test-Path -LiteralPath $lockedPath) 'Locked residual file disappeared'
        Assert (($messages -join "`n") -notmatch 'Uninstall complete\.') 'Locked uninstall falsely reported complete'
        Assert (Test-Path -LiteralPath (Join-Path $env:QB_HOME 'keep.txt')) 'Locked uninstall removed account data'
        Assert (@($scenario.Processes | Where-Object { $_.ProcessId -eq 999 }).Count -eq 1) 'Locked uninstall touched unrelated process'
        $locked.Dispose(); $script:locked=$null
        Write-Host 'Expected locked uninstall refusal recorded; no partial-install retry attempted.'
    }
    Case 'app-window-is-replaced-closed-rolled-back-and-removed' {
        $scenario=New-Scenario 'app-upgrade'
        $scenario.Processes.Add([pscustomobject]@{ProcessId=15;ExecutablePath=$scenario.App;CreationDate='old-app'})
        $refused=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en';NoStart=$true} } catch { $refused=$_.Exception.Message -match 'NoStart: installed processes are running' }
        Assert $refused 'NoStart ignored running processes'
        Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'}
        Assert ([IO.File]::ReadAllText($scenario.App) -eq 'new:quota-baton-app.exe') 'App was not replaced'
        $backup=@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'quota-baton-app.exe.old-*')
        Assert ($backup.Count -eq 1 -and [IO.File]::ReadAllText($backup[0].FullName) -eq 'old:quota-baton-app.exe') 'App rollback half missing'
        Assert ($scenario.Events.Contains('stop:quota-baton-app.exe')) 'Open app window kept running the old image'
        Assert (@($scenario.Events | Where-Object { $_ -match '^start:quota-baton-app' }).Count -eq 0) 'Installer opened the app window'
        # The pair of an older generation goes with its app half.
        [IO.File]::WriteAllText((Join-Path $scenario.Install 'quota-baton-app.exe.old-200101010000000000000'),'old rollback')
        Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'}
        Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'quota-baton-app.exe.old-*').Count -eq 1) 'App rollback generations pile up'
        $scenario.Processes.Add([pscustomobject]@{ProcessId=16;ExecutablePath=$scenario.App;CreationDate='app'})
        Invoke-FixtureScript $uninstaller @{InstallDir=$scenario.Install;Lang='en'}
        Assert (@($scenario.Processes | Where-Object { $_.ProcessId -eq 16 }).Count -eq 0) 'Uninstall left the app running'
        Assert (-not (Test-Path -LiteralPath $scenario.Install)) 'Uninstall left the app installed'

        $scenario=New-Scenario 'app-swap-failure' 'swap-app'
        $failed=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} } catch { $failed=$_.Exception.Message -match 'synthetic app copy failure' }
        Assert $failed 'App swap failure injection did not execute'
        foreach ($name in @('quota-baton.exe','quota-baton-tray.exe','quota-baton-app.exe')) { Assert ([IO.File]::ReadAllText((Join-Path $scenario.Install $name)) -eq ('old:'+$name)) "App copy failure did not restore $name" }
    }
    Case 'package-without-app-window-retires-the-installed-one' {
        $older=Join-Path $fixture 'older'; [void][IO.Directory]::CreateDirectory($older)
        foreach ($name in @('quota-baton.exe','quota-baton-tray.exe')) { [IO.File]::WriteAllText((Join-Path $older $name),'new:'+$name) }
        $olderZip=Join-Path $fixture 'older.zip'; [IO.Compression.ZipFile]::CreateFromDirectory($older,$olderZip)
        [IO.File]::WriteAllText(($olderZip+'.sha256'),(Get-FileHash -LiteralPath $olderZip).Hash)
        $scenario=New-Scenario 'app-downgrade'
        Invoke-FixtureScript $installer @{ZipPath=$olderZip;InstallDir=$scenario.Install;Yes=$true;Lang='en'}
        Assert (-not (Test-Path -LiteralPath $scenario.App)) 'Newer app stayed beside an older core'
        Assert (@(Get-ChildItem -LiteralPath $scenario.Install -Filter 'quota-baton-app.exe.old-*').Count -eq 1) 'Retired app was not kept for rollback'
        Assert ([IO.File]::ReadAllText($scenario.Tray) -eq 'new:quota-baton-tray.exe') 'Older package was not installed'
    }
    Case 'late-setup-failure-finally-restores-tray' {
        $scenario=New-Scenario 'late-failure' 'late'
        $failed=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} } catch { $failed=$_.Exception.Message -match 'synthetic late setup failure' }
        Assert $failed 'Late failure injection did not execute'
        Assert ($scenario.Events.Contains('stop:quota-baton-tray.exe')) 'Late failure did not pass old tray stop'
        Assert (@($scenario.Processes | Where-Object { $_.ExecutablePath -eq $scenario.Tray }).Count -ge 1) 'Finally left no tray after late failure'
    }
    Case 'swap-failure-preserves-or-restores-old-tray' {
        $scenario=New-Scenario 'swap-failure' 'swap'
        $failed=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} } catch { $failed=$_.Exception.Message -match 'synthetic tray copy failure' }
        Assert $failed 'Swap failure injection did not execute'
        Assert (([IO.File]::ReadAllText($scenario.Tray)) -eq 'old:quota-baton-tray.exe') 'Old tray binary not restored'
        Assert (@($scenario.Processes | Where-Object { $_.ExecutablePath -eq $scenario.Tray }).Count -ge 1) 'Swap failure left no old tray'
    }
    Case 'wire-failure-restores-parent-path-with-native-claude-not-on-original-path' {
        $scenario=New-Scenario 'wire-failure' 'wire'
        Assert (-not ($env:PATH -split ';' -contains $nativeBin)) 'Native Claude parent unexpectedly present before wire'
        $failed=$false
        try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} } catch { $failed=$_.Exception.Message -match 'synthetic wire apply failure' }
        Assert $failed 'Wire failure injection did not execute'
        Assert ($env:PATH -ceq $scenario.InputPath) 'Wire failure leaked process PATH change'
        Assert (@($scenario.Processes | Where-Object { $_.ExecutablePath -eq $scenario.Tray }).Count -ge 1) 'Wire failure left no tray'
    }
    Case 'full-plain-iex-null-pscmdlet-install-and-uninstall' {
        $scenario=New-Scenario 'plain-iex'
        Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} -PlainIex
        Assert ($scenario.Events.Contains('plain-iex-null')) 'IEX null PSCmdlet context not verified'
        Assert ($scenario.Events.Contains('cli:status')) 'Plain IEX installer did not complete full mock setup'
        Assert (([IO.File]::ReadAllText($scenario.Exe)) -eq 'new:quota-baton.exe') 'Plain IEX did not install fixture payload'
        Invoke-FixtureScript $uninstaller @{InstallDir=$scenario.Install;RemoveData=$true;Lang='en'} -PlainIex
        Assert (@($scenario.Events | Where-Object { $_ -eq 'plain-iex-null' }).Count -eq 2) 'Uninstall did not execute with null PSCmdlet'
        Assert ($scenario.Events.Contains('cli:unwire --apply')) 'Plain IEX did not request mocked unwire'
        Assert (-not (Test-Path -LiteralPath $scenario.Install)) 'Plain IEX uninstall did not remove synthetic install'
        Assert (-not (Test-Path -LiteralPath $env:QB_HOME)) 'Plain IEX RemoveData null guard did not remove synthetic data'
        [void][IO.Directory]::CreateDirectory($env:QB_HOME)
        [IO.File]::WriteAllText((Join-Path $env:QB_HOME 'keep.txt'),'synthetic-account-data')
    }
    Case 'plain-iex-null-pscmdlet-whatif-has-no-install-uninstall-or-data-effects' {
        $scenario=New-Scenario 'plain-iex-whatif'
        Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} -PlainIex -IexWhatIf $true
        Invoke-FixtureScript $uninstaller @{InstallDir=$scenario.Install;RemoveData=$true;Lang='en'} -PlainIex -IexWhatIf $true
        Assert (@($scenario.Events | Where-Object { $_ -eq 'plain-iex-null' }).Count -eq 2) 'WhatIf null context not verified for both scripts'
        Assert (@($scenario.Events | Where-Object { $_ -match '^(cli:|start:|stop:|user-path)' }).Count -eq 0) 'Null PSCmdlet WhatIf caused workflow side effects'
        Assert (([IO.File]::ReadAllText($scenario.Exe)) -eq 'old:quota-baton.exe') 'WhatIf changed fixture core'
        Assert (([IO.File]::ReadAllText($scenario.Tray)) -eq 'old:quota-baton-tray.exe') 'WhatIf changed fixture tray'
        Assert (Test-Path -LiteralPath (Join-Path $env:QB_HOME 'keep.txt')) 'WhatIf removed synthetic account data'
    }
    foreach ($extensionCase in @('absent','empty','no-exe','reordered')) {
        Case ('wire-environment-restore-' + $extensionCase) {
            if ($extensionCase -eq 'absent') { Remove-Item Env:PATHEXT -ErrorAction SilentlyContinue }
            elseif ($extensionCase -eq 'empty') { $env:PATHEXT='' }
            elseif ($extensionCase -eq 'no-exe') { $env:PATHEXT='.COM;.CMD;.BAT' }
            else { $env:PATHEXT='.COM;.CMD;.EXE;.BAT' }
            $scenario=New-Scenario ('extensions-'+$extensionCase) 'wire'
            $failed=$false
            try { Invoke-FixtureScript $installer @{ZipPath=$zip;InstallDir=$scenario.Install;Yes=$true;Lang='en'} } catch { $failed=$_.Exception.Message -match 'synthetic wire apply failure' }
            Assert $failed 'Wire environment failure injection did not execute or real target resolution failed'
            Assert ($env:PATH -ceq $scenario.InputPath) 'PATH not restored exactly after wire failure'
            Assert ($env:PATHEXT -ceq $scenario.InputPathExt) 'PATHEXT not restored exactly after wire failure'
            Assert ((Test-Path Env:PATHEXT) -eq $scenario.InputPathExtPresent) 'PATHEXT presence not restored'
        }
    }
} finally {
    if ($locked) { $locked.Dispose() }
    foreach ($junction in $junctions) { [void](Contained $junction); [IO.Directory]::Delete($junction) }
    [pscustomobject]@{
        runtime=$PSVersionTable.PSVersion.ToString(); installer_sha256=(Get-FileHash -LiteralPath $installer).Hash;
        uninstaller_sha256=(Get-FileHash -LiteralPath $uninstaller).Hash; harness_sha256=(Get-FileHash -LiteralPath $PSCommandPath).Hash;
        cases=@($receipts.ToArray()); limitations='Real filesystem and locked file; native CLI invocation, health, user PATH and deterministic copy failure are AST mocked. Actual RunCli process PATH/PATHEXT scope retained. Nonexecuting Claude finder checks reviewed extension ordering; no Rust wire or generated launcher execution. Fake process table; no live process/provider operations.'
    } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $EvidenceDir 'result.json') -Encoding UTF8
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name,$saved[$name],'Process') }
    Stop-Transcript | Out-Null
    $sandbox=[IO.Path]::GetFullPath((Join-Path $project '.work')).TrimEnd('\')+'\'
    Assert (([IO.Path]::GetFullPath($fixture)).StartsWith($sandbox,[StringComparison]::OrdinalIgnoreCase)) 'Unsafe fixture cleanup'
    Remove-Item -LiteralPath $fixture -Recurse -Force
}

# Puts on this Windows machine the `runix` command of the server it comes from. With
# RUNIX_TOKEN (better: the code of an invitation of the role `runner`), in a PowerShell
# opened as administrator, the machine becomes an agent of that server; what is given to
# the script goes to `runix agent install`.
#
#   irm SERVER/install.ps1 | iex
#   $env:RUNIX_TOKEN = 'rnxi_...'; irm SERVER/install.ps1 | iex
#   & ([scriptblock]::Create((irm SERVER/install.ps1))) --capacity 2
#
# RUNIX_INSTALL_DIR: where the command goes (C:\Program Files\RUNIX for an administrator,
# else %LOCALAPPDATA%\Programs\RUNIX).
# RUNIX_TLS_CA: the authority of the server, when Windows does not trust it.

# Everything is in a block called on the last line: a script cut on its way does nothing,
# and what it sets stays in it.
& {
    $ErrorActionPreference = 'Stop'
    # Its bar makes a download many times longer.
    $ProgressPreference = 'SilentlyContinue'

    $server = '@SERVER@'
    $sums = @{
@SUMS@
    }

    # That of the machine, in a PowerShell of 32 bits too.
    $arch = switch ("$env:PROCESSOR_ARCHITEW6432$env:PROCESSOR_ARCHITECTURE") {
        { $_ -like 'AMD64*' } { 'x86_64' }
        { $_ -like 'ARM64*' } { 'aarch64' }
        default { "$_".ToLowerInvariant() }
    }
    # Windows on ARM runs the programs of x86_64 too.
    if ($arch -eq 'aarch64' -and -not $sums['windows-aarch64']) { $arch = 'x86_64' }
    $sum = $sums["windows-$arch"]
    if (-not $sum) {
        throw "this server has no runix for windows-$arch (it has: @HAS@): put one there, as docs/operations.md says, or build it: cargo build --release -p runix-cli"
    }

    $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    $admin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $agent = $env:RUNIX_TOKEN -or $args.Count
    if ($agent -and -not $admin) {
        throw 'an agent is a service of Windows: open PowerShell with `Run as administrator`'
    }
    $dir = if ($env:RUNIX_INSTALL_DIR) { $env:RUNIX_INSTALL_DIR }
    elseif ($admin) { Join-Path $env:ProgramFiles 'RUNIX' }
    else { Join-Path $env:LOCALAPPDATA 'Programs\RUNIX' }
    $dir = (New-Item -ItemType Directory -Force -Path $dir).FullName
    $runix = Join-Path $dir 'runix.exe'
    $new = Join-Path $dir ".runix.$PID.exe"
    $old = Join-Path $dir ".runix.$PID.old"

    try {
        $from = "$server/install/runix-windows-$arch.exe"
        if ($env:RUNIX_TLS_CA) {
            & curl.exe -fsSL --cacert $env:RUNIX_TLS_CA -o $new $from
            if ($LASTEXITCODE -ne 0) { throw "$from was not fetched" }
        }
        else {
            Invoke-WebRequest -UseBasicParsing -Uri $from -OutFile $new
        }
        # Not `Get-FileHash`: a Windows PowerShell started from a PowerShell 7 looks for its
        # modules among those of the other, and has it no more.
        $file = [IO.File]::OpenRead($new)
        try { $hash = [Security.Cryptography.SHA256]::Create().ComputeHash($file) }
        finally { $file.Dispose() }
        $got = [BitConverter]::ToString($hash).Replace('-', '').ToLowerInvariant()
        if ($got -ne $sum) {
            throw "$from is not the one the server announced (SHA-256 $got, not $sum)"
        }
        $version = & $new --version
        if ($LASTEXITCODE -ne 0) {
            throw 'the runix of this server does not run on this machine (an older system?): build it here: cargo build --release -p runix-cli'
        }
        # The former may be running: Windows lets it be renamed, not replaced.
        Get-ChildItem -LiteralPath $dir -Filter '.runix.*.old' -Force |
            Remove-Item -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $runix) {
            # Who opens it opens the new one: the account of the service. By its path: the
            # module of this PowerShell, not that of another.
            Import-Module "$PSHOME\Modules\Microsoft.PowerShell.Security"
            Get-Acl -LiteralPath $runix | Set-Acl -LiteralPath $new -ErrorAction SilentlyContinue
            Move-Item -LiteralPath $runix -Destination $old
        }
        Move-Item -LiteralPath $new -Destination $runix
        Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
    }
    finally {
        Remove-Item -LiteralPath $new -Force -ErrorAction SilentlyContinue
    }
    Write-Host "$([char]0x2713) $version is $runix"
    if (($env:PATH -split ';') -notcontains $dir) {
        Write-Host "  $dir is not in the PATH: `$env:PATH += ';$dir'"
    }

    if (-not $agent) {
        Write-Host "  to make this machine an agent, as administrator: `$env:RUNIX_TOKEN = '...'; & '$runix' agent install --server $server --start"
        return
    }
    # PowerShell makes a list of `gpu,eu-west`: one word again.
    $options = @($args | ForEach-Object { $_ -join ',' })
    & $runix agent install --server $server --start @options
    if ($LASTEXITCODE -ne 0) { throw 'the agent is not installed' }
} @args

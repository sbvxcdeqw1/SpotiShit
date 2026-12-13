param(
    [ValidateSet('Edit','Start','Restart','Enable','Disable','Reapply','RouteOn','RouteOff','Test')]
    [string]$Mode = 'Edit',
    [int]$PreviousPid,
    [string]$PlayerPath
)

$ErrorActionPreference = 'Stop'
$port = 31367
$endpoint = "127.0.0.1:$port"
$xray = Join-Path $PSScriptRoot 'xray\xray.exe'
$soloist = Join-Path $PSScriptRoot 'soloist\soloist.exe'
$playerNames = @('SpotiShit.exe', 'PsstFast.exe')
if (-not $PlayerPath) {
    $PlayerPath = Join-Path $PSScriptRoot 'SpotiShit.exe'
    if (-not (Test-Path -LiteralPath $PlayerPath -PathType Leaf)) {
        $PlayerPath = Join-Path $PSScriptRoot 'PsstFast.exe'
    }
}
$app = [IO.Path]::GetFullPath($PlayerPath)
if ([IO.Path]::GetDirectoryName($app) -ne $PSScriptRoot -or $playerNames -notcontains [IO.Path]::GetFileName($app)) {
    throw 'The playback executable must be in the SpotiShit folder.'
}
$knownPlayers = @($playerNames | ForEach-Object { Join-Path $PSScriptRoot $_ })
$data = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Psst\vless'
$profile = Join-Path $data 'profile.dpapi'
$pidFile = Join-Path $data 'xray.pid'
$configPath = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'ProxiFyre\app-config.json'
$service = 'ProxiFyreService'
$utf8 = New-Object Text.UTF8Encoding($false)
[Console]::OutputEncoding = $utf8

function New-XrayConfig([string]$Link) {
    if ($Link.Length -gt 8192) { throw 'The VLESS link is too long.' }
    $uri = $null
    if (-not [Uri]::TryCreate($Link.Trim(), [UriKind]::Absolute, [ref]$uri) -or
        $uri.Scheme -ne 'vless' -or $uri.Port -lt 1 -or [string]::IsNullOrWhiteSpace($uri.Host)) {
        throw 'Enter a vless:// link with a server and port.'
    }
    $id = [Guid]::Empty
    if (-not [Guid]::TryParse($uri.UserInfo, [ref]$id)) { throw 'The VLESS link has an invalid UUID.' }
    Add-Type -AssemblyName System.Web
    $query = [Web.HttpUtility]::ParseQueryString($uri.Query)
    if ($query['allowInsecure'] -eq '1' -or $query['allowInsecure'] -eq 'true') {
        throw 'This VLESS profile disables certificate verification. Use a valid TLS profile.'
    }
    $type = if ($query['type']) { $query['type'] } else { 'tcp' }
    $security = if ($query['security']) { $query['security'] } else { 'none' }
    $stream = @{ network = $type; security = $security }
    if ($security -eq 'tls') {
        $stream.tlsSettings = @{ serverName = $query['sni'] }
        if ($query['fp']) { $stream.tlsSettings.fingerprint = $query['fp'] }
        if ($query['alpn']) { $stream.tlsSettings.alpn = $query['alpn'].Split(',') }
    } elseif ($security -eq 'reality') {
        if (-not $query['pbk'] -or -not $query['sni']) { throw 'The REALITY link is missing its public key or server name.' }
        $stream.realitySettings = @{ serverName = $query['sni']; password = $query['pbk']; shortId = [string]$query['sid'] }
        $stream.realitySettings.fingerprint = if ($query['fp']) { $query['fp'] } else { 'chrome' }
    } elseif ($security -ne 'none') { throw 'This VLESS security mode is unsupported.' }

    switch ($type) {
        { $_ -in 'tcp','raw' } {
            if ($query['headerType'] -and $query['headerType'] -ne 'none') { throw 'This TCP header mode is unsupported.' }
            break
        }
        'ws' { $stream.wsSettings = @{ path = [string]$query['path']; host = [string]$query['host'] }; break }
        'grpc' { $stream.grpcSettings = @{ serviceName = [string]$query['serviceName']; authority = [string]$query['authority']; multiMode = ($query['mode'] -eq 'multi') }; break }
        'httpupgrade' { $stream.httpupgradeSettings = @{ path = [string]$query['path']; host = [string]$query['host'] }; break }
        'xhttp' {
            $stream.xhttpSettings = @{ path = [string]$query['path']; host = [string]$query['host'] }
            if ($query['mode']) { $stream.xhttpSettings.mode = $query['mode'] }
            if ($query['extra']) { throw 'This XHTTP profile has advanced options. Import a standard share link.' }
            break
        }
        default { throw 'This VLESS transport is unsupported.' }
    }

    $user = @{ id = $id.ToString(); encryption = 'none' }
    if ($query['encryption']) { $user.encryption = $query['encryption'] }
    if ($query['flow']) { $user.flow = $query['flow'] }
    @{
        log = @{ loglevel = 'none' }
        inbounds = @(@{ listen = '127.0.0.1'; port = $port; protocol = 'socks'; settings = @{ auth = 'noauth'; udp = $true } })
        outbounds = @(@{
            protocol = 'vless'
            settings = @{ vnext = @(@{ address = $uri.DnsSafeHost; port = $uri.Port; users = @($user) }) }
            streamSettings = $stream
        })
    } | ConvertTo-Json -Depth 12 -Compress
}

function Start-Xray([string]$Json, [switch]$Test) {
    if (-not (Test-Path -LiteralPath $xray -PathType Leaf)) { throw 'Xray Core is missing beside SpotiShit.' }
    $info = New-Object Diagnostics.ProcessStartInfo($xray)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.Arguments = if ($Test) { 'run -test -config stdin:' } else { 'run -config stdin:' }
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    $payload = $utf8.GetBytes($Json)
    try { $process.StandardInput.BaseStream.Write($payload, 0, $payload.Length) }
    finally {
        $process.StandardInput.Close()
        [Array]::Clear($payload, 0, $payload.Length)
    }
    if ($Test) {
        if (-not $process.WaitForExit(5000)) { $process.Kill(); throw 'Xray profile validation timed out.' }
        if ($process.ExitCode -ne 0) { throw 'Xray rejected the VLESS profile settings.' }
    }
    $process
}

function Test-LocalProxy {
    $client = New-Object Net.Sockets.TcpClient
    try {
        $connect = $client.ConnectAsync('127.0.0.1', $port)
        if (-not $connect.Wait(200)) { return $false }
        $stream = $client.GetStream()
        $stream.ReadTimeout = 400
        $hello = [byte[]](5, 1, 0)
        $stream.Write($hello, 0, $hello.Length)
        return ($stream.ReadByte() -eq 5 -and $stream.ReadByte() -eq 0)
    } catch { return $false }
    finally { $client.Dispose() }
}

function Get-OwnXray {
    if (Test-Path -LiteralPath $pidFile) {
        $id = 0
        if ([int]::TryParse((Get-Content -LiteralPath $pidFile -Raw).Trim(), [ref]$id)) {
            $process = Get-Process -Id $id -ErrorAction SilentlyContinue
            if ($process -and $process.Path -eq $xray) { return $process }
        }
    }
}

function Wait-ForProxy($Process) {
    for ($i = 0; $i -lt 30; $i++) {
        if ($Process.HasExited) { throw 'Xray exited before opening the local proxy.' }
        if (Test-LocalProxy) { return }
        Start-Sleep -Milliseconds 100
    }
    throw 'Xray did not open the local proxy.'
}

function Test-ProxySpotify {
    $curl = Join-Path ([Environment]::GetFolderPath('System')) 'curl.exe'
    # Any HTTPS response confirms the connection and certificate. No Spotify token is sent.
    $status = & $curl --silent --output NUL --write-out '%{http_code}' --max-time 12 --noproxy 'localhost,127.0.0.1' --proxy "socks5h://$endpoint" 'https://api.spotify.com/'
    if ($LASTEXITCODE -ne 0 -or $status -notmatch '^[2-5][0-9]{2}$') {
        throw 'The VLESS server did not connect to Spotify. Check the link or server.'
    }
}

function Test-SpotiShitRoute($Rule) {
    $names = @($Rule.appNames)
    if ($Rule.socks5ProxyEndpoint -ne $endpoint -or $names.Count -lt 2 -or $names.Count -gt 3) { return $false }
    $players = @($names | Where-Object {
        $_ -is [string] -and [IO.Path]::IsPathRooted($_) -and $playerNames -contains [IO.Path]::GetFileName($_)
    })
    if ($players.Count -ne ($names.Count - 1)) { return $false }
    $directory = Split-Path -Parent $players[0]
    return ($names -contains (Join-Path $directory 'soloist\soloist.exe')) -and
        ($players | Where-Object { (Split-Path -Parent $_) -ne $directory }).Count -eq 0
}

function New-RouteConfig($InputConfig, [bool]$Enabled) {
    $obj = $InputConfig
    $other = @($obj.proxies | Where-Object {
        -not (Test-SpotiShitRoute $_)
    })
    if ($Enabled) {
        if ($other | Where-Object { $_.socks5ProxyEndpoint -eq $endpoint }) {
            throw 'The dedicated Psst proxy port is already used by another route.'
        }
        $obj.proxies = @([pscustomobject]@{
            appNames = @($knownPlayers | Where-Object { $_ -eq $app -or (Test-Path -LiteralPath $_ -PathType Leaf) }) + @($soloist)
            socks5ProxyEndpoint = $endpoint
            supportedProtocols = @('TCP','UDP')
        }) + $other
    } else {
        $obj.proxies = $other
    }
    return $obj
}

function Set-Route([bool]$Enabled) {
    $current = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
    $obj = New-RouteConfig $current $Enabled
    $staged = "$configPath.psst-$([Guid]::NewGuid().ToString('N')).tmp"
    $backup = "$configPath.psst-backup"
    [IO.File]::WriteAllText($staged, ($obj | ConvertTo-Json -Depth 30), $utf8)
    [IO.File]::Replace($staged, $configPath, $backup)
    try {
        Restart-Service -Name $service -ErrorAction Stop
        (Get-Service -Name $service).WaitForStatus('Running', [TimeSpan]::FromSeconds(10))
    } catch {
        [IO.File]::Replace($backup, $configPath, [System.Management.Automation.Language.NullString]::Value)
        if ((Get-Service -Name $service).Status -eq 'Running') {
            Restart-Service -Name $service -ErrorAction SilentlyContinue
        } else {
            Start-Service -Name $service -ErrorAction SilentlyContinue
        }
        throw 'ProxiFyre did not accept the route. The previous configuration was restored.'
    }
}

function Apply-Route([bool]$Enabled) {
    $action = if ($Enabled) { 'RouteOn' } else { 'RouteOff' }
    $powerShell = Join-Path $PSHOME 'powershell.exe'
    $argumentLine = '-NoProfile -File "' + $PSCommandPath + '" -Mode ' + $action + ' -PlayerPath "' + $app + '"'
    $process = Start-Process -FilePath $powerShell -ArgumentList $argumentLine -Verb RunAs -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw 'Could not apply the dedicated ProxiFyre route.' }
}

function Read-Profile {
    $bytes = [Security.Cryptography.ProtectedData]::Unprotect(
        [IO.File]::ReadAllBytes($profile), $null, 'CurrentUser')
    try { $utf8.GetString($bytes) }
    finally { [Array]::Clear($bytes, 0, $bytes.Length) }
}

function Write-Profile([string]$Json) {
    $bytes = $utf8.GetBytes($Json)
    $stage = "$profile.$([Guid]::NewGuid().ToString('N')).new"
    try {
        $cipher = [Security.Cryptography.ProtectedData]::Protect($bytes, $null, 'CurrentUser')
        [IO.File]::WriteAllBytes($stage, $cipher)
        if (Test-Path -LiteralPath $profile) {
            [IO.File]::Replace($stage, $profile, [System.Management.Automation.Language.NullString]::Value)
        }
        else { [IO.File]::Move($stage, $profile) }
    } finally {
        [Array]::Clear($bytes, 0, $bytes.Length)
        Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue
    }
}

function Stop-OwnSoloist {
    Get-Process -Name soloist -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $soloist } |
        Stop-Process -ErrorAction Stop
}

function Disable-Profile {
    Stop-OwnSoloist
    Apply-Route $false
    $process = Get-OwnXray
    if ($process) { $process.Kill() }
    Remove-Item -LiteralPath $profile,$pidFile -ErrorAction SilentlyContinue
}

function Enable-Profile([string]$Link) {
    $json = New-XrayConfig $Link
    $null = Start-Xray $json -Test
    $previous = Get-OwnXray
    $old = if (Test-Path -LiteralPath $profile) { Read-Profile }
    if ($previous) { $previous.Kill(); $null = $previous.WaitForExit(2000) }
    $process = $null
    try {
        if (Test-LocalProxy) { throw 'The dedicated Psst proxy port is already in use.' }
        $process = Start-Xray $json
        Wait-ForProxy $process
        Test-ProxySpotify
        Stop-OwnSoloist
        Set-Content -LiteralPath $pidFile -Value $process.Id -Encoding ascii
        Write-Profile $json
        try { Apply-Route $true }
        catch {
            if ($old) { Write-Profile $old }
            else { Remove-Item -LiteralPath $profile -ErrorAction SilentlyContinue }
            throw
        }
    } catch {
        if ($process -and -not $process.HasExited) { $process.Kill(); $null = $process.WaitForExit(2000) }
        if ($old) {
            $restored = Start-Xray $old
            Set-Content -LiteralPath $pidFile -Value $restored.Id -Encoding ascii
        } else {
            Remove-Item -LiteralPath $pidFile -ErrorAction SilentlyContinue
        }
        throw
    }
}

try {
    if ($Mode -eq 'RouteOn' -or $Mode -eq 'RouteOff') {
        Set-Route ($Mode -eq 'RouteOn')
        exit 0
    }
    Add-Type -AssemblyName System.Security
    if ($Mode -eq 'Test') {
        $sample = 'vless://00000000-0000-4000-8000-000000000001@example.org:443?security=tls&type=ws&path=%2Faudio'
        $null = Start-Xray (New-XrayConfig $sample) -Test
        $sample = 'vless://00000000-0000-4000-8000-000000000001@example.org:443?security=reality&type=tcp&flow=xtls-rprx-vision&sni=example.org&pbk=hSDwCYkwp1R0i33ctD73Wg2_Og0mOBr066SpjqqbTmo&sid=0123'
        $null = Start-Xray (New-XrayConfig $sample) -Test
        if (-not (Test-LocalProxy)) {
            $testXray = Start-Xray (New-XrayConfig $sample)
            try { Wait-ForProxy $testXray }
            finally {
                if (-not $testXray.HasExited) { $testXray.Kill(); $null = $testXray.WaitForExit(2000) }
            }
        }
        $original = [pscustomobject]@{
            proxies = @([pscustomobject]@{ appNames = @('other.exe','PsstFast.exe'); socks5ProxyEndpoint = '127.0.0.1:10080' })
            logLevel = 'Warn'
        }
        $saved = $original | ConvertTo-Json -Depth 20 -Compress
        $enabled = New-RouteConfig $original $true
        if ($enabled.proxies.Count -ne 2 -or $enabled.proxies[0].socks5ProxyEndpoint -ne $endpoint) {
            throw 'Dedicated route priority test failed.'
        }
        $disabled = New-RouteConfig $enabled $false
        if (($disabled | ConvertTo-Json -Depth 20 -Compress) -ne $saved) {
            throw 'Existing rules were not preserved.'
        }
        $beforeMove = $saved | ConvertFrom-Json
        $beforeMove.proxies = @([pscustomobject]@{
            appNames = @('C:\Old SpotiShit\PsstFast.exe', 'C:\Old SpotiShit\soloist\soloist.exe')
            socks5ProxyEndpoint = $endpoint
        }) + @($beforeMove.proxies)
        $moved = New-RouteConfig $beforeMove $true
        if ($moved.proxies.Count -ne 2 -or $moved.proxies[0].appNames -notcontains $app -or
            $moved.proxies[0].appNames -notcontains $soloist) {
            throw 'The SpotiShit rule was not moved to the new installation.'
        }
        'Synthetic TLS and REALITY profiles, local SOCKS5 handshake and route preservation verified.'
        exit 0
    }
    if ($Mode -eq 'Reapply') {
        if (-not (Test-Path -LiteralPath $profile -PathType Leaf)) {
            throw 'VLESS profile is missing.'
        }
        Apply-Route $true
        exit 0
    }

    if ($Mode -eq 'Start' -or $Mode -eq 'Restart') {
        if (-not (Test-Path -LiteralPath $profile)) { exit 0 }
        $routing = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
        $rule = $routing.proxies | Select-Object -First 1
        $serviceRunning = (Get-Service -Name $service).Status -eq 'Running'
        $routeReady = $rule.socks5ProxyEndpoint -eq $endpoint -and
            $rule.appNames -contains $app -and $rule.appNames -contains $soloist -and $serviceRunning
        $installed = (Get-ItemProperty -LiteralPath 'HKCU:\Software\SpotiShit\Installer' -Name InstallFolder -ErrorAction SilentlyContinue).InstallFolder
        if ($Mode -eq 'Start' -and -not $routeReady -and $installed -and
            $PSScriptRoot -eq [IO.Path]::GetFullPath($installed).TrimEnd('\')) {
            Apply-Route $true
            $routing = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
            $rule = $routing.proxies | Select-Object -First 1
        }
        if ($rule.socks5ProxyEndpoint -ne $endpoint -or $rule.appNames -notcontains $app -or
            $rule.appNames -notcontains $soloist -or (Get-Service -Name $service).Status -ne 'Running') {
            throw 'The dedicated ProxiFyre route is unavailable. Reapply the VLESS profile.'
        }
        $process = Get-OwnXray
        if ($Mode -eq 'Restart') {
            if ($process -and $process.Id -ne $PreviousPid) {
                throw 'The local proxy changed while starting. Reopen SpotiShit.'
            }
            if ($process) {
                $launcherId = (Get-CimInstance Win32_Process -Filter "ProcessId = $PID").ParentProcessId
                $instances = Get-Process -Name 'SpotiShit','PsstFast' -ErrorAction SilentlyContinue |
                    Where-Object { $_.Id -ne $launcherId -and $knownPlayers -contains $_.Path }
                if ($instances) { throw 'Close the previous SpotiShit window before reopening it.' }
            }
        } elseif ($process -and (Test-LocalProxy)) { exit 0 }
        $json = Read-Profile
        if ($process) {
            $process.Kill()
            if (-not $process.WaitForExit(2000)) { throw 'The previous Psst proxy did not stop.' }
        }
        if (Test-LocalProxy) { throw 'The dedicated Psst proxy port is already in use.' }
        $process = Start-Xray $json
        try {
            Wait-ForProxy $process
            Set-Content -LiteralPath $pidFile -Value $process.Id -Encoding ascii
        } catch {
            if (-not $process.HasExited) { $process.Kill() }
            throw
        }
        exit 0
    }

    if ($Mode -eq 'Enable') {
        New-Item -ItemType Directory -Force -Path $data | Out-Null
        $link = [Console]::In.ReadLine()
        if ([string]::IsNullOrWhiteSpace($link)) { throw 'VLESS link is missing.' }
        Enable-Profile $link
        exit 0
    }
    if ($Mode -eq 'Disable') {
        if (Test-Path -LiteralPath $profile) { Disable-Profile }
        exit 0
    }

    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    New-Item -ItemType Directory -Force -Path $data | Out-Null
    $dialog = New-Object Windows.Forms.Form
    $dialog.Text = "SpotiShit $([char]0x00b7) VLESS"
    $dialog.ClientSize = New-Object Drawing.Size(500, 198)
    $dialog.StartPosition = 'CenterScreen'
    $dialog.FormBorderStyle = 'FixedDialog'
    $dialog.MaximizeBox = $false
    $caption = New-Object Windows.Forms.Label
    $caption.SetBounds(18, 18, 464, 42)
    $caption.Text = 'Paste your vless:// link. SpotiShit stores it encrypted for your Windows account.'
    $field = New-Object Windows.Forms.TextBox
    $field.SetBounds(18, 64, 464, 28)
    $field.UseSystemPasswordChar = $true
    $state = New-Object Windows.Forms.Label
    $state.SetBounds(18, 106, 464, 35)
    $state.Text = if (Test-Path -LiteralPath $profile) { 'VLESS profile is enabled.' } else { 'VLESS profile is off.' }
    $enable = New-Object Windows.Forms.Button
    $enable.Text = 'Test and enable'
    $enable.SetBounds(330, 151, 152, 30)
    $disable = New-Object Windows.Forms.Button
    $disable.Text = 'Disable'
    $disable.SetBounds(222, 151, 96, 30)
    $disable.Enabled = Test-Path -LiteralPath $profile
    $reuse = New-Object Windows.Forms.Button
    $reuse.Text = 'Применить сохранённый VLESS'
    $reuse.SetBounds(18, 151, 192, 30)
    $reuse.Enabled = Test-Path -LiteralPath $profile
    $reuse.Add_Click({
        $reuse.Enabled = $false
        $state.Text = 'Настраиваем маршрут для этой установки…'
        $dialog.Refresh()
        try {
            Apply-Route $true
            $state.Text = 'Готово. Запустите SpotiShit снова.'
        } catch { $state.Text = $_.Exception.Message }
        finally { $reuse.Enabled = Test-Path -LiteralPath $profile }
    })
    $enable.Add_Click({
        $enable.Enabled = $false
        $disable.Enabled = $false
        $state.Text = 'Testing VLESS and applying your route…'
        $dialog.Refresh()
        try {
            Enable-Profile $field.Text
            $field.Clear()
            $state.Text = 'Enabled. Restart SpotiShit to reconnect.'
        } catch { $state.Text = $_.Exception.Message }
        finally {
            $enable.Enabled = $true
            $disable.Enabled = Test-Path -LiteralPath $profile
            $reuse.Enabled = Test-Path -LiteralPath $profile
        }
    })
    $disable.Add_Click({
        try {
            Disable-Profile
            $disable.Enabled = $false
            $reuse.Enabled = $false
            $state.Text = 'Disabled. Restart SpotiShit to reconnect.'
        } catch { $state.Text = $_.Exception.Message }
    })
    $dialog.Controls.AddRange(@($caption,$field,$state,$reuse,$enable,$disable))
    $dialog.AcceptButton = $enable
    [void]$dialog.ShowDialog()
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.Application]::EnableVisualStyles()

$title = 'SpotiShit · Spotify Soloist'
$downloads = 'https://developer.spotify.com/personal/documentation/soloist/reference/downloads-and-updates'
$windowsArchive = 'https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip'
$engine = Join-Path $PSScriptRoot 'soloist\soloist.exe'
$launcher = Join-Path $PSScriptRoot 'Start-Psst-Soloist.ps1'
$cache = [Environment]::GetFolderPath('LocalApplicationData')
$key = Join-Path $cache 'Psst\soloist\key.dpapi'

function Install-OfficialSoloist {
    $folder = Split-Path -Parent $engine
    New-Item -ItemType Directory -Path $folder -Force | Out-Null
    $work = Join-Path $folder ('.setup-' + [Guid]::NewGuid().ToString('N'))
    $archive = Join-Path $work 'soloist.zip'
    $unpacked = Join-Path $work 'unpacked'
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        Write-Host 'Загружаем Soloist с сервера Spotify…'
        Invoke-WebRequest -Uri $windowsArchive -OutFile $archive -UseBasicParsing -TimeoutSec 90
        Expand-Archive -LiteralPath $archive -DestinationPath $unpacked
        $files = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter 'soloist.exe')
        if ($files.Count -ne 1 -or $files[0].Length -eq 0) {
            throw 'В архиве Spotify не найден один файл soloist.exe.'
        }
        $notices = Join-Path $files[0].DirectoryName 'THIRD_PARTY_LICENSES.txt'
        if (Test-Path -LiteralPath $notices -PathType Leaf) {
            Copy-Item -LiteralPath $notices -Destination $folder
        }
        Move-Item -LiteralPath $files[0].FullName -Destination $engine
    } finally {
        $resolvedWork = (Resolve-Path -LiteralPath $work).Path
        $resolvedFolder = (Resolve-Path -LiteralPath $folder).Path
        if ((Split-Path -Parent $resolvedWork) -eq $resolvedFolder) {
            Remove-Item -LiteralPath $resolvedWork -Recurse -Force
        }
    }
}

try {
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        try { Install-OfficialSoloist }
        catch {
            [void][System.Windows.Forms.MessageBox]::Show(
                "Не удалось загрузить Soloist. Можно выбрать файл вручную.`n$($_.Exception.Message)",
                $title, 'OK', 'Warning')
        }
    }
    if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
        $source = (Get-ItemProperty -LiteralPath 'HKCU:\Software\SpotiShit\Installer' -Name Source -ErrorAction SilentlyContinue).Source
        $selection = [System.Windows.Forms.OpenFileDialog]::new()
        try {
            $selection.Title = 'Выберите soloist.exe из официальной сборки Spotify'
            $selection.Filter = 'Spotify Soloist (soloist.exe)|soloist.exe'
            if ($source) {
                $nearInstaller = Join-Path $source 'soloist\soloist.exe'
                if (Test-Path -LiteralPath $nearInstaller -PathType Leaf) {
                    $selection.InitialDirectory = Split-Path -Parent $nearInstaller
                    $selection.FileName = 'soloist.exe'
                }
            }
            if ($selection.ShowDialog() -ne 'OK') {
                $answer = [System.Windows.Forms.MessageBox]::Show(
                    'Открыть официальную страницу загрузки Spotify Soloist? После распаковки архива снова запустите настройку.',
                    $title, 'YesNo', 'Information')
                if ($answer -eq 'Yes') { Start-Process $downloads }
                return
            }
            if ([IO.Path]::GetFileName($selection.FileName) -ine 'soloist.exe') {
                throw 'Выберите файл soloist.exe из официальной сборки Spotify.'
            }
            $folder = Split-Path -Parent $engine
            New-Item -ItemType Directory -Path $folder -Force | Out-Null
            Copy-Item -LiteralPath $selection.FileName -Destination $engine
            $notices = Join-Path (Split-Path -Parent $selection.FileName) 'THIRD_PARTY_LICENSES.txt'
            if (Test-Path -LiteralPath $notices -PathType Leaf) {
                Copy-Item -LiteralPath $notices -Destination $folder
            }
        } finally {
            $selection.Dispose()
        }
    }

    if (-not (Test-Path -LiteralPath $key -PathType Leaf)) {
        $pairing = [System.Windows.Forms.Form]::new()
        try {
            $pairing.Text = $title
            $pairing.ClientSize = [Drawing.Size]::new(410, 108)
            $pairing.FormBorderStyle = 'FixedDialog'
            $pairing.MaximizeBox = $false
            $pairing.MinimizeBox = $false
            $pairing.StartPosition = 'CenterScreen'
            $hint = [System.Windows.Forms.Label]::new()
            $hint.Text = 'Создайте ключ Spotify Soloist, затем нажмите «Ввести ключ».'
            $hint.SetBounds(14, 14, 380, 40)
            $createKey = [System.Windows.Forms.Button]::new()
            $createKey.Text = 'Создать ключ Soloist'
            $createKey.SetBounds(14, 62, 195, 32)
            $createKey.Add_Click({ Start-Process 'https://developer.spotify.com/dashboard/soloist' })
            $enterKey = [System.Windows.Forms.Button]::new()
            $enterKey.Text = 'Ввести ключ'
            $enterKey.SetBounds(220, 62, 175, 32)
            $enterKey.DialogResult = 'OK'
            $pairing.Controls.AddRange(@($hint, $createKey, $enterKey))
            $pairing.AcceptButton = $enterKey
            if ($pairing.ShowDialog() -ne 'OK') { return }
        } finally {
            $pairing.Dispose()
        }
    }
    & $launcher -SkipKeyPage
    [void][System.Windows.Forms.MessageBox]::Show(
        'В официальном Spotify откройте список устройств и выберите SpotiShit. Затем включите трек в SpotiShit.',
        $title, 'OK', 'Information')
} catch {
    [void][System.Windows.Forms.MessageBox]::Show($_.Exception.Message, $title, 'OK', 'Error')
    exit 1
}

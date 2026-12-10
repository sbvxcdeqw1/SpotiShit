$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.Application]::EnableVisualStyles()

$title = 'SpotiShit · Spotify Soloist'
$downloads = 'https://developer.spotify.com/personal/documentation/soloist/reference/downloads-and-updates'
$engine = Join-Path $PSScriptRoot 'soloist\soloist.exe'
$launcher = Join-Path $PSScriptRoot 'Start-Psst-Soloist.ps1'
$cache = [Environment]::GetFolderPath('LocalApplicationData')
$key = Join-Path $cache 'Psst\soloist\key.dpapi'

try {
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

    if (Test-Path -LiteralPath $key -PathType Leaf) {
        [void][System.Windows.Forms.MessageBox]::Show(
            'Soloist готов. SpotiShit использует ключ, уже сохранённый в этом профиле Windows.',
            $title, 'OK', 'Information')
    } else {
        [void][System.Windows.Forms.MessageBox]::Show(
            'Для первой привязки введите свой ключ Spotify Soloist в консоли.',
            $title, 'OK', 'Information')
        & $launcher
    }
} catch {
    [void][System.Windows.Forms.MessageBox]::Show($_.Exception.Message, $title, 'OK', 'Error')
    exit 1
}

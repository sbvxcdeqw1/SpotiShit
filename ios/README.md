# SpotiShit для iPhone

Прототип хранит медиатеку на iPhone и играет очередь в порядке списка. Для импортированных аудиофайлов используется AVFoundation. Треки, добавленные по ссылкам Spotify, передаются напрямую в Rust-движок `psst-core`.

Для входа нужен Client ID приложения из [Spotify Developer Dashboard](https://developer.spotify.com/dashboard) с зарегистрированным Redirect URI `spotishit-ios://callback`. В SpotiShit нажмите **Spotify**, войдите через браузер и вставьте ссылку на трек. Требуется доступ аккаунта к API Spotify и выдача аудиоключа для конкретного трека. Если сервер отклоняет аудиоключ, приложение показывает ошибку. Токен обновления хранится в Связке ключей iPhone.

Долгим нажатием на трек откройте **«Выбрать Canvas»** и добавьте собственный видеоклип. На экране плеера iPhone клип зацикливается без звука и останавливается на паузе или при уходе из приложения.

В CarPlay предусмотрены список треков, системный экран воспроизведения и управление общей очередью. На iOS 26 приложение передаёт доступный Canvas из Spotify или импортированный клип в систему как анимированную обложку. Вертикальный ролик преобразуется в квадратный фрагмент до восьми секунд. На поверхностях без поддержки анимации используется обычная обложка. Показ анимации зависит от системной поверхности и головного устройства. [Документация Apple по анимированным обложкам](https://developer.apple.com/documentation/mediaplayer/providing-animated-artwork-for-media-items)

## Сборка

GitHub Actions собирает Swift-приложение и статически линкует Rust-движок. Неподписанный `SpotiShit-iOS-unsigned.ipa` доступен в артефактах задачи **Build iPhone prototype**. Этот файл требует подписи для установки.

На Mac с Xcode 26 и Rust можно собрать такой же неподписанный IPA командой `bash ios/build-ipa.sh`. Для сборки с подписью сначала выполните `rustup target add aarch64-apple-ios` и `SDKROOT="$(xcrun --sdk iphoneos --show-sdk-path)" IPHONEOS_DEPLOYMENT_TARGET=17.0 cargo build --locked --release -p spotishit-ios-engine --target aarch64-apple-ios` из корня репозитория. Сгенерируйте проект командой `cd ios && xcodegen generate`, откройте его в Xcode и выберите команду разработчика и bundle ID.

Для проверки CarPlay на реальном автомобиле добавьте `ios/CarPlay.entitlements` в настройку **Code Signing Entitlements** и подпишите приложение профилем, в котором Apple одобрила `com.apple.developer.carplay-audio` для этого bundle ID. [Документация Apple по CarPlay](https://developer.apple.com/carplay/)

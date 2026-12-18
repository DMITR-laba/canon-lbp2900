# Canon LBP2900 — Print Studio (Rust CAPT + Wi-Fi/HTTPS Bridge + Android)

Высокопроизводительный драйвер, сервер печати, веб-интерфейс и Android-приложение для принтера **Canon LBP2900** на Windows 11 (протокол CAPT).

## Возможности
- **Чистый Rust-стек (`capt-core`, `usb-transport`, `ipp-bridge`, `canon-lbp2900`)**: быстрая растеризация, прямая передача по USB (`VID_04A9 / PID_2676`) и IPP/HTTP-мост без сторонних тяжелых служб.
- **Bento Studio UI + Quick Print Studio**: веб-интерфейс на `http://127.0.0.1:16310` с очередью печати, 3D-мастером ручной двусторонней печати и командной палитрой (`Ctrl+K`).
- **Удаленная печать (Wi-Fi + HTTPS-туннель)**: привязка устройств по 6-значному PIN или Smart QR (`/connect`), работа из другой сети Wi-Fi / 4G через HTTPS-туннель (например, Tuna CLI) и оффлайн-буфер заданий (Spool) с Wake-on-LAN.
- **Android-клиент (`CanonLbp2900-Mobile.apk`)**: печать PDF и фото с телефона (включая системное «Поделиться»), встроенный QR-сканер, просмотр очереди и переключение между LAN и HTTPS-туннелем.
- **Автообновление через GitHub Releases**: преднастроено на репозиторий `DMITR-laba/canon-lbp2900` с проверкой `SHA256SUMS.txt`, бэкапом `.bak.exe` и автооткатом.

## Быстрая сборка

### Windows (Rust)
```powershell
cargo test --workspace --release
cargo build --release --bin canon-lbp2900
```

### Android APK
```powershell
powershell -ExecutionPolicy Bypass -File android\build.ps1
```
*(Для подписи используется локальный keystore, исключенный из репозитория через `.gitignore`.)*

## Лицензия
Проект опубликован для открытых обновлений приложения Canon LBP2900 Studio.

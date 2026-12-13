# TrayMixer на Rust

Сборка для Windows использует Rust 1.88 или новее с целью `x86_64-pc-windows-msvc` и MSVC Build Tools. Команды запускаются из корня репозитория.

```powershell
.\build.cmd
.\TrayMixer.exe
```

`--startup` или `--background` запускает TrayMixer со свёрнутым окном. Повторный запуск без аргументов открывает уже запущенный микшер.

Настройки Windows-версии хранятся в `HKCU\Software\TrayMixer`. Микшер использует сохранённые имена и скрытые ползунки, горячую клавишу, язык, фон, параметры экрана и сопряжение с Android. Запись автозапуска использует имя `TrayMixer`.

Офлайн-установщик включает Rust-версию микшера. Для сборки мастера установки и его тестов нужен .NET Framework 4.

```powershell
.\rust\installer\build.ps1 -Mixer .\TrayMixer.exe
.\rust\installer\build.ps1 -Mixer .\TrayMixer.exe -Test
```

Файл `TrayMixer-Setup.exe` и его SHA-256 записываются в `rust\target\installer`. Проверки используют временную папку, тестовые ярлыки и отдельные ключи реестра для установки и автозапуска.

Для контрольного сравнения можно собрать прежний микшер командой `.\build.cmd --csharp .\TrayMixer-CSharp.exe`.

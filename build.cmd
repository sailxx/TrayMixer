@echo off
setlocal
cd /d "%~dp0" || exit /b 1
if /i "%~1"=="--csharp" goto reference
set "OUTPUT=TrayMixer.exe"
if not "%~1"=="" set "OUTPUT=%~1"
cargo build --manifest-path rust\Cargo.toml --release --locked --target x86_64-pc-windows-msvc --target-dir rust\target || exit /b 1
copy /Y "rust\target\x86_64-pc-windows-msvc\release\traymixer.exe" "%OUTPUT%" >nul || exit /b 1
exit /b 0

:reference
shift
set CSC="%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /noconfig /nologo /target:winexe /platform:x64 /optimize+ /unsafe+ /debug- /win32manifest:app.manifest /r:System.dll /r:System.Core.dll /r:System.Windows.Forms.dll /r:System.Drawing.dll /r:System.Management.dll /r:System.Security.dll /r:System.Web.Extensions.dll
set WINMD=%SystemRoot%\System32\WinMetadata
set WINRT=/r:"%WINMD%\Windows.Media.winmd" /r:"%WINMD%\Windows.Foundation.winmd" /r:"%WINMD%\Windows.Devices.winmd" /r:"%SystemRoot%\Microsoft.NET\assembly\GAC_MSIL\System.Runtime\v4.0_4.0.0.0__b03f5f7f11d50a3a\System.Runtime.dll"
set WPF=%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319\WPF
set AUTOMATION=/r:"%WPF%\UIAutomationClient.dll" /r:"%WPF%\UIAutomationTypes.dll" /r:"%WPF%\WindowsBase.dll"
set SOURCES=TrayMixer.cs Audio.cs Brightness.cs BlueLight.cs HeadsetBattery.cs WindowsMedia.cs BatteryTray.cs BatteryStrip.cs FrostedWallpaper.cs AndroidRemote.cs
set "OUTPUT=TrayMixer-CSharp.exe"
if not "%~1"=="" set "OUTPUT=%~1"
rem The icon is drawn by the app itself (--make-icon), so build twice if it is missing
if not exist TrayMixer.ico (
  %CSC% %WINRT% %AUTOMATION% /out:TrayMixer.exe %SOURCES% || exit /b 1
  start "" /wait "%~dp0TrayMixer.exe" --make-icon TrayMixer.ico || exit /b 1
)
%CSC% %WINRT% %AUTOMATION% /out:"%OUTPUT%" /win32icon:TrayMixer.ico %SOURCES%

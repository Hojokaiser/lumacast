@echo off
rem Optional one-time unlock: lets phones (Android 11+) and Win+K (Android 13+) find the
rem LumaCast app on this Android TV. LumaCast works without it for Linux senders.
rem Run again after each TV restart.
rem
rem   Network debugging (port 5555):   start-helper.cmd 192.168.1.60
rem   Wireless debugging (pairing):    start-helper.cmd 192.168.1.60:37123 192.168.1.60:41234 123456
rem                                    (connect address, pairing address, pairing code as the TV shows them)
rem
rem Needs: Developer options on the TV, the LumaCast app installed and opened, and adb (Android platform-tools).
setlocal
if "%~1"=="" (
  echo Usage: %~nx0 ^<TV IP[:port]^> [^<pairing IP:port^> ^<pairing code^>]
  exit /b 1
)
set "TV=%~1"
echo %TV% | find ":" >nul || set "TV=%TV%:5555"
where adb >nul 2>nul || set "PATH=%LOCALAPPDATA%\Android\Sdk\platform-tools;%PATH%"
where adb >nul 2>nul || (echo adb not found. Install Android platform-tools. & exit /b 1)

if not "%~3"=="" (
  adb pair %~2 %~3 || exit /b 1
)
adb connect %TV% || exit /b 1
echo If the TV asks to allow debugging, choose Always allow, then press a key.
adb -s %TV% wait-for-device
adb -s %TV% shell "P=io.github.lumacast; pkill -f $P.Helper; CLASSPATH=$(pm path $P.Lumacast | cut -d: -f2) nohup app_process / $P.Helper > /data/local/tmp/lumacast-helper.log 2>&1 &"
timeout /t 4 >nul
adb -s %TV% shell cat /data/local/tmp/lumacast-helper.log
echo.
echo Done. LumaCast shows "Visible" when phones and PCs can find it.

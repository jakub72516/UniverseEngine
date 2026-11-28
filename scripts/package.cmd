@echo off
rem Package release binaries and docs. Usage: scripts\package.cmd [output-dir]
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0package.ps1" %*
exit /b %ERRORLEVEL%

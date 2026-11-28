@echo off
rem Run Cargo inside the MSVC developer environment so link.exe and the
rem Windows SDK are available. Usage: scripts\cargo.cmd <cargo args...>
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if exist "%VSWHERE%" (
  for /f "usebackq delims=" %%i in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VSDIR=%%i"
)
if defined VSDIR (
  call "%VSDIR%\VC\Auxiliary\Build\vcvars64.bat" >nul
) else (
  echo warning: Visual Studio C++ tools not found; relying on existing environment.
)
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
cargo %*
exit /b %ERRORLEVEL%

@echo off
setlocal
where gradle >nul 2>nul
if errorlevel 1 (
  echo gradle not found in PATH. Install Gradle 9.2+ or use an IDE with Gradle support. 1>&2
  exit /b 1
)
gradle %*
endlocal

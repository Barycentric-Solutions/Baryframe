@echo off
rem Owner-editable, stdin-only example. Do not pass arguments.
rem For a continuation, call baryframe-cli directly with --session SESSION.
setlocal
set "BARYFRAME_HOME=C:\Baryframe"
set "BARYFRAME_PROJECT=Site"
set "BARYFRAME_SUBSCRIPTION=1"
set "BARYFRAME_KEEP=10m"
"%BARYFRAME_HOME%\baryframe-cli.exe" run --json --quiet --subscription --execution vm --timeout 30m
exit /b %errorlevel%

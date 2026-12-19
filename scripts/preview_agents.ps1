# Runs only the preview build's loopback tests. The release installer is
# already complete. Never add the local CLI fixture to its resources.
$ErrorActionPreference = 'Stop'
python -IB scripts/prepare_codex.py --check
if ($LASTEXITCODE) { exit $LASTEXITCODE }

if ($IsWindows) {
    # Windows local mode uses known folders and verifies the complete
    # distribution. Neither PATH nor the bundled executable supplies it.
    python -IB scripts/windows_cli_fixture.py --codex-only
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}

$binary = if ($IsWindows) { 'codex.exe' } else { 'codex' }
$env:PONDS_CODEX_TEST_BINARY = Join-Path $env:GITHUB_WORKSPACE "desktop/src-tauri/codex-agent/$binary"
cargo test --release --locked -p thousandponds-runtime --lib agent::tests:: -- --ignored --test-threads=1 --nocapture
if ($LASTEXITCODE) { exit $LASTEXITCODE }

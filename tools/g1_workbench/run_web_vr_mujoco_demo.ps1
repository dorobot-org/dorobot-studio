# Product launcher: starts the WebXR/MuJoCo DSIM simulation bridge for Studio live preview.
param(
    [int]$WebPort = 18420,
    [int]$ControlPort = 18510,
    [int]$DataPort = 18511,
    [int]$Width = 640,
    [int]$Height = 480,
    [string]$Scene = "workshop-four-stations-realistic",
    [string]$Camera = "studio_workstation",
    [string]$StreamCameras = "studio_workstation,head,left_wrist,right_wrist",
    [string]$Profile = "unitree_g1_23dof_dex1",
    [string]$Device = "g1-sim-01",
    [string]$OutputDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $OutputDir) {
    $OutputDir = Join-Path $RepoRoot ".cache\web_vr_sim"
}
$WorkspaceParent = Split-Path $RepoRoot -Parent
$VenvCandidates = @(
    $env:DOROBOT_PYTHON,
    (Join-Path $RepoRoot ".venv-g1\Scripts\python.exe"),
    (Join-Path $WorkspaceParent "dorobot-nexus\.venv-g1\Scripts\python.exe"),
    (Join-Path (Split-Path $WorkspaceParent -Parent) "dorobot-nexus\.venv-g1\Scripts\python.exe")
) | Where-Object { $_ -and (Test-Path $_) }
$VenvPython = if ($VenvCandidates) { $VenvCandidates[0] } else { "python" }
$TmpDir = if ($env:DOROBOT_TMP) { $env:DOROBOT_TMP } else { Join-Path $RepoRoot ".cache\tmp" }
$Env:TMP = $TmpDir
$Env:TEMP = $TmpDir
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

$ServerScript = Join-Path $RepoRoot "tools\g1_workbench\dsim_mujoco_server.py"
Write-Host "Starting real Unitree G1 + Studio scene ($Scene, cam=$Camera) via $VenvPython ..."
$MujocoProc = Start-Process -FilePath $VenvPython -ArgumentList @(
    $ServerScript,
    "--host", "127.0.0.1",
    "--control-port", "$ControlPort",
    "--data-port", "$DataPort",
    "--width", "$Width",
    "--height", "$Height",
    "--scene", $Scene,
    "--camera", $Camera,
    "--stream-cameras", $StreamCameras,
    "--profile", $Profile
) -PassThru -NoNewWindow

try {
    $HealthUrl = "http://127.0.0.1:$ControlPort/health"
    $Ready = $false
    for ($i = 0; $i -lt 60; $i++) {
        Start-Sleep -Milliseconds 250
        if ($MujocoProc.HasExited) {
            throw "MuJoCo DSIM server exited early with code $($MujocoProc.ExitCode)"
        }
        try {
            $resp = Invoke-RestMethod -Uri $HealthUrl -TimeoutSec 2
            if ($resp.ok) {
                $Ready = $true
                break
            }
        } catch {}
    }
    if (-not $Ready) {
        throw "Timed out waiting for MuJoCo DSIM server at $HealthUrl"
    }

    Push-Location $RepoRoot
    try {
        & cargo run --locked -p dorobot-robotics-ui --no-default-features --example web_vr_sim -- `
            --port $WebPort `
            --dsim "127.0.0.1:$ControlPort,$DataPort" `
            --profile $Profile `
            --device $Device `
            --output $OutputDir
    } finally {
        Pop-Location
    }
} finally {
    if ($MujocoProc -and -not $MujocoProc.HasExited) {
        Write-Host "Stopping MuJoCo DSIM server (PID $($MujocoProc.Id)) ..."
        Stop-Process -Id $MujocoProc.Id -Force -ErrorAction SilentlyContinue
    }
}

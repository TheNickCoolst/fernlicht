# Build with scripts/make-windows-ffmpeg.sh --bench, then run on Windows with
# fernlicht-bench.exe and a full FFmpeg build containing ffprobe and libvmaf.
# Only synthetic video is used. Rates exclude FLV, transport headers and parity.
# -Scene Scroll needs drawtext, Consolas and about 1 GiB of temporary space.
param(
    [string] $Bench = ".\fernlicht-bench.exe",
    [string] $Ffmpeg = "ffmpeg.exe",
    [string[]] $Cases = @("x264", "x264Auto", "stockAV1", "previousAV1", "fastAV1", "AV1", "savingAV1", "qualityAV1", "H264", "HEVC", "flat"),
    [ValidateSet("Motion", "Continuous", "Scroll")]
    [string] $Scene = "Motion"
)

$ErrorActionPreference = "Stop"
$Bench = (Resolve-Path $Bench).Path
$Ffmpeg = (Get-Command $Ffmpeg -CommandType Application).Source
$probe = Join-Path (Split-Path $Ffmpeg) "ffprobe.exe"
$nv = "-tune ull -multipass disabled -rc-lookahead 0 -zerolatency 1 -delay 0 -forced-idr 1 -rc vbr -b:v 0"
$av = "-c:v av1_nvenc -preset p4 -highbitdepth 1 $nv"
$av60 = "-c:v av1_nvenc -preset p5 -highbitdepth 1 $nv"
$profiles = @{
    x264 = "-c:v libx264 -preset ultrafast -tune zerolatency -b:v 18000k"
    previousX264 = "-c:v libx264 -preset veryfast -tune zerolatency -crf 22"
    x264Auto = "-c:v libx264 -preset veryfast -tune zerolatency -crf 26 -aq-mode 2"
    stockAV1 = "$av -cq 39"
    previousAV1 = "$av -cq 37 -still_cq 24 -still_step 4 -move_cq 37 -move_period 6 -move_weak 8 -move_edge 12"
    # Compare the fast profile on the same input even though the host picks
    # this profile only above 60 fps for a fully adaptive encoder.
    fastAV1 = "$av -cq 37 -still_cq 24 -still_step 7 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6"
    AV1 = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6"
    savingAV1 = "$av60 -cq 37 -still_cq 30 -still_step 5 -move_cq 37 -move_period 20 -move_weak 13.5 -move_edge 6"
    qualityAV1 = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 6 -move_weak 3 -move_edge 6"
    # NVENC SDK 13.0 sweep candidates (untested on hardware yet):
    av1NonRefP = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -nonref_p 1"
    av1SpatialAQ = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -spatial-aq 1 -aq-strength 12"
    av1TemporalAQ = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -temporal-aq 1"
    av1Refs4 = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -refs 4"
    av1ChromaPos = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -qp_cb_offset 4"
    av1ChromaNeg = "$av60 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 -qp_cb_offset -4"
    av1UHQ = "-c:v av1_nvenc -preset p5 -highbitdepth 1 -tune uhq -multipass disabled -rc-lookahead 0 -zerolatency 1 -delay 0 -forced-idr 1 -rc vbr -b:v 0 -cq 37"
    hevc444Lossless = "-c:v hevc_nvenc -preset p4 -tune lossless -rgb_mode yuv444 -multipass disabled -rc-lookahead 0 -zerolatency 1 -delay 0 -forced-idr 1"
    H264 = "-c:v h264_nvenc -preset p1 $nv -cq 28 -still_cq 22 -still_step 3 -move_cq 28 -move_period 6 -move_weak 3 -move_edge 4"
    HEVC = "-c:v hevc_nvenc -preset p1 $nv -cq 29 -still_cq 20 -still_step 3 -move_cq 29 -move_period 6 -move_weak 2 -move_edge 4"
}
# The intermediate H.264 and HEVC settings saved more bits at lower quality.
$profiles.previousH264 = $profiles.H264.Replace("-move_weak 3", "-move_weak 5")
$profiles.previousHEVC = $profiles.HEVC.Replace("-move_weak 2", "-move_weak 5")

function New-ScrollReference {
    # Render one page of synthetic telemetry. Scroll by six pixels per frame
    # for three seconds, then keep the last view unchanged for two seconds.
    $font = Join-Path $env:WINDIR "Fonts\consola.ttf"
    if (!(Test-Path -LiteralPath $font)) { throw "Consolas is required for the scrolling test" }
    $font = $font.Replace('\', '/').Replace(':', '\:')
    1..96 | ForEach-Object {
        "{0:D4}   FRAME {1:D6}   stream {2:D2}   {3:X8}    1920 x 1080    {4,5} bytes    queue {5,2}    decoded {6:D5}    video  60 fps" -f `
            $_, ($_ * 163), ($_ % 13), ($_ * 124109), (320 + ($_ * 3171) % 45000), ($_ % 16), ($_ * 73)
    } | Set-Content -Encoding Ascii -Path text.txt
    $page = "color=0x101722:s=1920x2160:r=60,trim=end_frame=1," +
        "drawtext=fontfile='$font':textfile=text.txt:fontsize=24:x=30:y=12:line_spacing=6:fontcolor=0xe6edf3," +
        "tpad=stop_mode=clone:stop=179,crop=1920:1080:0:n*6,tpad=stop_mode=clone:stop=120"
    & $Ffmpeg -nostdin -loglevel error -f lavfi -i $page -frames:v 300 -pix_fmt yuv420p -f yuv4mpegpipe reference.y4m
    if ($LASTEXITCODE) { throw "Could not render the scrolling reference" }
}

function Measure-EncodedFrames($program, $inputOptions, $profile, $count) {
    $options = $profile.Split(' ', [StringSplitOptions]::RemoveEmptyEntries)
    & $program -nostdin -loglevel error @inputOptions -frames:v $count @options `
        -maxrate 18000k -bufsize 1800k -bf 0 -fps_mode passthrough -g 3600 -y -f flv video.flv
    if ($LASTEXITCODE) { throw "Encode failed for $profile" }
    $sizes = @(& $probe -v error -select_streams v -show_entries packet=size -of csv=p=0 video.flv)
    if ($LASTEXITCODE -or $sizes.Count -ne $count) { throw "Expected $count encoded pictures" }
    [int[]]$sizes
}

function Measure-FlatScreen {
    # Model one returned picture per nudge, including the final hide. Check
    # the chosen stopping point against the decoded picture after 40 nudges.
    $flat = @("-f", "lavfi", "-i", "color=0x1e293b:size=1920x1080:rate=60")
    $sizes = Measure-EncodedFrames $Bench $flat $profiles.AV1 41
    $tiny = 0
    $stop = 40
    for ($i = 1; $i -lt 40; $i++) {
        if ($sizes[$i] -le 160) { $tiny++ } else { $tiny = 0 }
        if ($tiny -eq 7) { $stop = $i + 1; break }
    }
    $hashes = @(& $Ffmpeg -nostdin -loglevel error -i video.flv -f framemd5 - | Where-Object { $_ -notmatch '^#' })
    if ($LASTEXITCODE -or $hashes.Count -ne 41) { throw "Decoded frame count mismatch" }
    [pscustomobject]@{
        Case = "flat"
        Nudges = $stop
        OldRefinementBytes = ($sizes[1..40] | Measure-Object -Sum).Sum
        NewRefinementBytes = ($sizes[1..$stop] | Measure-Object -Sum).Sum
        SamePixels = ($hashes[$stop].Split(',')[-1] -eq $hashes[40].Split(',')[-1])
    }
}

$dir = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
Push-Location $dir.FullName
try {
    $source = @("-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=60,trim=end_frame=180,tpad=stop_mode=clone:stop=120")
    $motionFrames = 180
    if ($Scene -eq "Continuous") {
        $motionFrames = 300
        $source = @("-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=60,trim=end_frame=300")
    } elseif ($Scene -eq "Scroll" -and ($Cases -ne "flat")) {
        New-ScrollReference
        $source = @("-i", "reference.y4m")
    }
    foreach ($case in $Cases) {
        if ($case -eq "flat") { Measure-FlatScreen; continue }
        if (!$profiles.ContainsKey($case)) { throw "Unknown case $case" }
        $runner = if ($case -in "x264","previousX264","x264Auto","stockAV1") { $Ffmpeg } else { $Bench }
        $sizes = Measure-EncodedFrames $runner $source $profiles[$case] 300
        # Compare matching picture numbers. Subsampling can line up with the
        # refresh period and over-represent high-quality reference pictures.
        $align = "settb=1/60,setpts=N,format=yuv420p"
        $score = "libvmaf=n_threads=4:log_fmt=json:log_path=score.json:shortest=1"
        & $Ffmpeg -nostdin -loglevel error -i video.flv @source `
            -filter_complex "[0:v]$align[d];[1:v]$align[r];[d][r]$score" -f null -
        if ($LASTEXITCODE) { throw "VMAF failed for $case" }
        $report = Get-Content -Raw score.json | ConvertFrom-Json
        $scores = @($report.frames | ForEach-Object { $_.metrics.vmaf })
        if ($scores.Count -ne 300) { throw "Expected 300 scores for $case" }
        $moving = 0..($motionFrames - 1)
        $heldVmaf = $heldBytes = $peakHeldBytes = $null
        if ($motionFrames -lt $sizes.Count) {
            $held = $motionFrames..($sizes.Count - 1)
            $heldVmaf = [math]::Round(($scores[$held] | Measure-Object -Average).Average, 3)
            $counts = $sizes[$held] | Measure-Object -Sum -Maximum
            $heldBytes = $counts.Sum
            $peakHeldBytes = $counts.Maximum
        }
        [pscustomobject]@{
            Case = $case
            Scene = $Scene
            Frames = $sizes.Count
            Kbps = [math]::Round(($sizes | Measure-Object -Sum).Sum * 8 / 5000, 1)
            MotionKbps = [math]::Round(($sizes[$moving] | Measure-Object -Sum).Sum * 8 * 60 / ($motionFrames * 1000), 1)
            MeanVmaf = [math]::Round($report.pooled_metrics.vmaf.mean, 3)
            MotionVmaf = [math]::Round(($scores[$moving] | Measure-Object -Average).Average, 3)
            HeldVmaf = $heldVmaf
            P5Vmaf = [math]::Round(($scores | Sort-Object)[14], 3)
            HeldBytes = $heldBytes
            PeakHeldBytes = $peakHeldBytes
        }
    }
} finally {
    Pop-Location
    Remove-Item -LiteralPath $dir.FullName -Recurse -Force
}

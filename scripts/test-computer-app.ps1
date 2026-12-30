# Checks the bridge's real desktop helper against two real windows: what a picture of one app shows,
# and that input meant for it never reaches the other. It moves the mouse, clicks and types,
# so run it in Windows Sandbox. Usage: powershell -ExecutionPolicy Bypass -File test-computer-app.ps1 [bridge file]
param([string]$Bridge = "$PSScriptRoot\..\npm\bridge\claude-agent-sdk-bridge.mjs", [string]$Form)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms

if ($Form) {
    # A test app in its own process: title, x, y, width, height, color, file for what it received.
    $title, $x, $y, $width, $height, $color, $log = $Form -split '\|'
    $window = New-Object Windows.Forms.Form -Property @{ Text = $title; StartPosition = 'Manual'; Left = $x; Top = $y; Width = $width; Height = $height; BackColor = $color; TopMost = ($title -eq 'Over') }
    $button = New-Object Windows.Forms.Button -Property @{ Text = 'Save'; Left = 20; Top = 20; Width = 80; Height = 30; BackColor = 'White' }
    $button.Add_Click({ Add-Content -Encoding UTF8 $log 'click' })
    $box = New-Object Windows.Forms.TextBox -Property @{ Left = 20; Top = 70; Width = 80 }
    $box.Add_TextChanged({ Add-Content -Encoding UTF8 $log "text $($box.Text)" })
    $list = New-Object Windows.Forms.ListBox -Property @{ Left = 20; Top = 110; Width = 80; Height = 60; SelectionMode = 'MultiExtended' }
    $list.Items.AddRange(@('A', 'B', 'C'))
    $list.Add_SelectedIndexChanged({ Add-Content -Encoding UTF8 $log "rows $($list.SelectedItems.Count)" })
    # Two thin buttons on top of each other, and one that keeps its app from answering.
    $keep = New-Object Windows.Forms.Button -Property @{ Text = 'Keep (&K)'; Left = 120; Top = 20; Width = 80; Height = 22; BackColor = 'White' }
    $drop = New-Object Windows.Forms.Button -Property @{ Text = 'Drop'; Left = 120; Top = 42; Width = 80; Height = 22; BackColor = 'White' }
    $query = New-Object Windows.Forms.Button -Property @{ Text = 'Query'; Left = 120; Top = 90; Width = 80; Height = 22; BackColor = 'White' }
    $keep.Add_Click({ Add-Content -Encoding UTF8 $log 'keep' })
    $drop.Add_Click({ Add-Content -Encoding UTF8 $log 'drop' })
    # Not Start-Sleep: a waiting STA thread still answers other processes.
    $query.Add_Click({ [Threading.Thread]::Sleep(1500); Add-Content -Encoding UTF8 $log 'query' })
    $window.Controls.AddRange(@($box, $button, $list, $keep, $drop, $query))
    # A process started hidden also hides the first window it shows, so that one goes to waste.
    $window.Show(); $window.Hide()
    [Windows.Forms.Application]::Run($window)
    exit
}

$code = [IO.File]::ReadAllText((Resolve-Path $Bridge)).Replace("`r`n", "`n")
function Get-Raw($name) { ($code -split "const $name = String.raw``", 2, 'SimpleMatch')[1].Split([string[]]@('`;'), 'None')[0] }
$source = (Get-Raw 'DESKTOP_SOURCE') -replace '(?m)^ *(?://.*)?\n' -replace '(?m)^ +'
$env:DEVEZ_DESKTOP_SOURCE = $source.Substring(0, 30000); $env:DEVEZ_DESKTOP_SOURCE_2 = $source.Substring(30000)
$start = New-Object Diagnostics.ProcessStartInfo 'powershell.exe', ('-NoProfile -NonInteractive -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes((Get-Raw 'DESKTOP_HELPER'))))
$start.UseShellExecute = $false; $start.RedirectStandardInput = $true; $start.RedirectStandardOutput = $true
$helper = [Diagnostics.Process]::Start($start)
function Send($command) { $helper.StandardInput.WriteLine($command); $helper.StandardOutput.ReadLine() }
function Read-Text($reply) { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($reply.Substring(3))) }
function Assert($ok, $what) { if (-not $ok) { throw "failed: $what" } }
function Get-Color($x, $y, $app) {
    $reply = Send "shot $x $y 8 8 8 8$app"
    Assert ($reply.StartsWith('ok ')) $reply
    $picture = [Drawing.Bitmap]::FromStream([IO.MemoryStream][Convert]::FromBase64String($reply.Split(' ')[1]))
    $pixel = $picture.GetPixel(4, 4); $picture.Dispose()
    if ([Math]::Abs($pixel.R - 128) -lt 12 -and [Math]::Abs($pixel.G - 128) -lt 12 -and [Math]::Abs($pixel.B - 128) -lt 12) { 'gray' }
    elseif ($pixel.R -gt 200 -and $pixel.B -lt 60) { 'red' } elseif ($pixel.B -gt 200 -and $pixel.R -lt 60) { 'blue' } else { "$pixel" }
}

$logs = 1..2 | ForEach-Object { [IO.Path]::GetTempFileName() }
$apps = @(@('Under|100|100|500|400|Red|' + $logs[0]), @('Over|400|250|400|300|Blue|' + $logs[1])) | ForEach-Object {
    Start-Process powershell.exe -PassThru -WindowStyle Hidden -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Form `"$_`""
}
try {
    $under, $over = $apps | ForEach-Object Id
    for ($i = 0; $i -lt 60 -and -not (($list = Read-Text (Send 'apps')) -match "(?m)^$under\t" -and $list -match "(?m)^$over\t"); $i++) { Start-Sleep -Milliseconds 250 }
    Assert ($list -match "(?m)^$under\tpowershell\t0\tUnder$") "apps: $list"
    Assert ((Send "front @$under") -eq 'ok ') 'front'
    Start-Sleep -Milliseconds 300
    $bounds = (Send "bounds @$under").Substring(3) -split ',' | ForEach-Object { [int]$_ }
    Assert ([Math]::Abs($bounds[0] - 100) -le 10 -and [Math]::Abs($bounds[2] - 500) -le 20) "bounds $bounds"

    # The covered part and everything outside are gray; without an app the picture is the screen as it is.
    Assert ((Get-Color 300 400 " @$under") -eq 'red') "own part $(Get-Color 300 400 " @$under")"
    Assert ((Get-Color 570 450 " @$under") -eq 'gray') "covered part $(Get-Color 570 450 " @$under")"
    Assert ((Get-Color 700 150 " @$under") -eq 'gray') "outside $(Get-Color 700 150 " @$under")"
    Assert ((Get-Color 570 450 '') -eq 'blue') "whole screen $(Get-Color 570 450 '')"

    # The button is 20,20 inside the client area, which starts below the title bar.
    $title = [Windows.Forms.SystemInformation]::CaptionHeight + 2 * [Windows.Forms.SystemInformation]::FrameBorderSize.Height
    $save = "$(100 + 8 + 60) $(100 + $title + 35)"
    $null = Send "move $save"
    Assert ((Read-Text (Send "name $save")) -eq 'Save') "name $(Read-Text (Send "name $save"))"
    Assert ((Send "click 2 4 $save @$under") -eq 'ok ') 'click'
    Start-Sleep -Milliseconds 300
    Assert ((Get-Content -Encoding UTF8 $logs[0]) -contains 'click') 'the click did not arrive'

    # The user's mouse moves all the while, once a millisecond as real ones do: the clicks still land
    # where they were meant. SetCursorPos would not do for it, since no mouse sends that and no hook sees it.
    Add-Type 'using System; using System.Runtime.InteropServices; using System.Threading; public static class Shaker { [DllImport("user32.dll")] static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra); [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint ms); static volatile bool on; static Thread thread; public static void Start(int x, int y) { timeBeginPeriod(1); on = true; thread = new Thread(() => { while (on) { mouse_event(0x8001, x, y, 0, UIntPtr.Zero); Thread.Sleep(1); } }); thread.Start(); } public static void Stop() { on = false; thread.Join(); } }'
    # Only input that is not the helper's counts as the user's, a held button included.
    $null = Send 'move 300 420'
    Start-Sleep -Milliseconds 100
    Assert ((Send 'idle') -eq 'ok 2147483647 0') "own input: $(Send 'idle')"
    $null = Send 'mouse 2 0'; $own = Send 'idle'; $null = Send 'mouse 4 0'
    Assert ($own -eq 'ok 2147483647 0') "own button: $own"
    $before = @(Get-Content -Encoding UTF8 $logs[0]).Count
    $primary = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    [Shaker]::Start([int]((300 * 65536 + 32768) / $primary.Width), [int]((420 * 65536 + 32768) / $primary.Height))
    try { foreach ($i in 1..10) { Assert ((Send "click 2 4 $save @$under") -eq 'ok ') 'click'; Start-Sleep -Milliseconds 60; $shaken = Send 'idle'; Assert ([int]$shaken.Split(' ')[1] -lt 100) "idle while the mouse moved: $shaken" } }
    finally { [Shaker]::Stop() }
    # The window writes its log slower than it is clicked.
    for ($i = 0; $i -lt 30; $i++) {
        $received = @(Get-Content -Encoding UTF8 $logs[0] | Select-Object -Skip $before)
        if ($received.Count -ge 10) { break }
        Start-Sleep -Milliseconds 100
    }
    Assert (($received -join ' ') -eq ((@('click') * 10) -join ' ')) "clicks while the mouse moved: $received"

    # The name meant decides: the same name beside the pointer is found, another button is refused.
    function Send-Aim($name) { (Read-Text (Send "aim $([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($name))) @$under")) -replace "`t", ' ' -replace ' \d+ \d+$' }
    $null = Send "move $(100 + 8 + 160) $(100 + $title + 53)"
    Assert ((Send-Aim 'Drop') -eq 'ok Drop') 'aim ok'
    Assert ((Send-Aim 'Print') -eq 'refused Drop') 'aim refused'
    Assert ((Send-Aim 'keep') -eq 'moved Keep (&K)' -or (Read-Text (Send 'name')) -like 'Keep*') 'aim moved'
    Assert ((Read-Text (Send 'name')) -like 'Keep*') "the pointer is on $(Read-Text (Send 'name'))"

    # An app busy with a click does not answer until it is done.
    Assert ((Send "answers 500 @$under") -eq 'ok 1') 'answers'
    $null = Send "click 2 4 $(100 + 8 + 160) $(100 + $title + 101) @$under"
    Start-Sleep -Milliseconds 50
    Assert ((Send "answers 500 @$under") -eq 'ok 0') 'busy'
    Assert ((Send "answers 3000 @$under") -eq 'ok 1') 'done'
    Assert ((Get-Content -Encoding UTF8 $logs[0]) -contains 'query') 'the query did not finish'

    $null = Send 'move 570 450'
    $refused = Send "mouse 2 0 @$under"
    $null = Send 'mouse 4 0'
    Assert ($refused -match "^err Another app's window .*Over.* is there") $refused

    # The keyboard: refused while the other app has it, delivered once this one is in front.
    $null = Send "front @$over"
    $refused = Send "text eA== @$under"
    Assert ($refused -match "^err Another app's window .*Over.* has the keyboard") $refused
    Assert ((Send "front @$under") -eq 'ok ') 'front again'
    $null = Send "click 2 4 $(100 + 8 + 60) $(100 + $title + 80) @$under"
    Start-Sleep -Milliseconds 200
    Assert ((Send "text eA== @$under") -eq 'ok ') 'text'
    Start-Sleep -Milliseconds 300
    Assert ((Get-Content -Encoding UTF8 $logs[0]) -contains 'text x') 'the text did not arrive'
    Assert (-not (Get-Content -Encoding UTF8 $logs[1])) "the other app received: $(Get-Content -Encoding UTF8 $logs[1])"

    # A minimized app comes back, and one without a window says so.
    $null = Send "key 91 1 @$under"; $null = Send 'key 40 1'; $null = Send 'key 40 3'; $null = Send 'key 40 1'; $null = Send 'key 40 3'; $null = Send 'key 91 3'
    Start-Sleep -Milliseconds 800
    Assert ((Send "bounds @$under") -eq 'ok ') 'minimized'
    Assert ((Send "front @$under") -eq 'ok ') 'restore'
    Start-Sleep -Milliseconds 600
    Assert ((Send "bounds @$under").Length -gt 5) 'restored bounds'
    Assert ((Send 'front @4') -match '^err That app has no window') 'no window'
    'ok: one app is pictured and controlled alone'
}
finally {
    $helper.StandardInput.Close()
    $apps | Where-Object { -not $_.HasExited } | Stop-Process
    Remove-Item $logs -ErrorAction SilentlyContinue
}

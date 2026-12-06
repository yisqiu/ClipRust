#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Seed','Check','Measure','Search')][string]$Mode = 'Seed',
    [ValidateSet(5000,100000)][int]$Count = 5000,
    [string]$FixtureRoot = (Join-Path (Split-Path $PSScriptRoot) 'dist\perf-fixtures'),
    [string]$Executable = (Join-Path (Split-Path $PSScriptRoot) 'dist\ClipRust-v0.1.10.exe'),
    [ValidateRange(60,600)][int]$HiddenSeconds = 60,
    [ValidateRange(0,300)][int]$HoldSeconds = 0
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$case = Join-Path $FixtureRoot $Count
$roaming = Join-Path $case 'roaming'
$local = Join-Path $case 'local'
$db = Join-Path $local 'ClipRust\clipboard.sqlite3'
$query = 'P1NeedleNoMatch'
if ($Mode -eq 'Seed') {
    if (Test-Path -LiteralPath $db) { throw "Fixture already exists: $db" }
    [IO.Directory]::CreateDirectory((Split-Path $db)) | Out-Null
    $settings = Join-Path $roaming 'ClipRust'
    [IO.Directory]::CreateDirectory($settings) | Out-Null
    [IO.File]::WriteAllLines((Join-Path $settings 'config.toml'), [string[]]@(
        'listen_enabled = false', 'hide_on_blur = false', 'autostart = false',
        'hotkey = "Win+V"', "max_items = $Count", '[window]',
        'width = 440.0', 'height = 460.0', 'x = 600.0', 'y = 180.0'
    ))
    $seed = @'
import hashlib, pathlib, re, sqlite3, sys, time
db, source, count = sys.argv[1:]
count = int(count)
schema = re.search(r'const SCHEMA: &str = "(.*?)";', pathlib.Path(source).read_text(encoding='utf-8'), re.S)[1]
now = int(time.time()*1000)
def row(i):
    s = f'Fixture record {i:06d} ' + ('中文 fixed synthetic benchmark text ' * 12)
    ts = now - (count-i)*4
    return (i, s, hashlib.sha256(s.encode()).digest(), 'P1Fixture', len(s), ts, ts, int(i % 100 == 0), int(i % 500 == 0))
with sqlite3.connect(db) as c:
    c.executescript(schema)
    c.executemany('INSERT INTO clips(id,content,hash,source_app,char_count,created_at,last_used_at,favorite,pinned) VALUES(?,?,?,?,?,?,?,?,?)', map(row,range(1,count+1)))
    assert c.execute('SELECT count(*) FROM clips').fetchone() == (count,)
    assert c.execute("SELECT count(*) FROM clips WHERE content LIKE '%P1NeedleNoMatch%'").fetchone() == (0,)
'@
    python -X utf8 -c $seed $db (Join-Path $repo 'src\db.rs') $Count
    if ($LASTEXITCODE) { throw "Fixture generation failed ($LASTEXITCODE)" }
    Get-Item -LiteralPath $db | Select-Object FullName,Length
    return
}
if (![Environment]::Is64BitProcess) { throw 'The Windows input fixture requires x64 PowerShell.' }
if (!(Test-Path -LiteralPath $db)) { throw 'Run Seed first.' }

Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class ClipPerf {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X,Y; }
    [StructLayout(LayoutKind.Explicit,Size=40)] struct Input {
        [FieldOffset(0)] public uint type;
        [FieldOffset(8)] public ushort vk;
        [FieldOffset(10)] public ushort scan;
        [FieldOffset(12)] public uint flags;
    }
    delegate bool EnumCallback(IntPtr h,IntPtr p);
    [DllImport("user32")] static extern bool EnumWindows(EnumCallback cb,IntPtr p);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr h,out uint pid);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h,StringBuilder s,int n);
    [DllImport("user32")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    [DllImport("user32")] static extern bool SetWindowPos(IntPtr h,IntPtr after,int x,int y,int w,int height,uint flags);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr h,out Rect r);
    [DllImport("user32")] static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32")] static extern IntPtr WindowFromPoint(Point p);
    [DllImport("user32")] static extern IntPtr GetDC(IntPtr w);
    [DllImport("user32")] static extern int ReleaseDC(IntPtr w,IntPtr dc);
    [DllImport("gdi32")] static extern uint GetPixel(IntPtr dc,int x,int y);
    [DllImport("user32")] static extern bool SetCursorPos(int x,int y);
    [DllImport("user32")] static extern void mouse_event(uint f,uint x,uint y,uint d,UIntPtr e);
    [DllImport("user32")] static extern uint SendInput(uint n,Input[] i,int size);
    public static IntPtr Window(uint pid) {
        IntPtr result=IntPtr.Zero;
        EnumWindows((h,p)=>{uint owner;GetWindowThreadProcessId(h,out owner);if(owner!=pid)return true;
            var title=new StringBuilder(64);GetWindowTextW(h,title,title.Capacity);
            if(title.ToString()!="ClipRust")return true;result=h;return false;},IntPtr.Zero);
        return result;
    }
    static IntPtr placed = IntPtr.Zero;
    public static bool HasInitialFrame(IntPtr h) {
        if (h == IntPtr.Zero || !IsWindowVisible(h)) return false;
        if (placed != h) {
            placed=h;
            SetWindowPos(h,new IntPtr(-1),0,0,0,0,0x4013);
        }
        return HasFrame(h,true);
    }
    // Observe the orange selected-row stripe in the composited desktop.
    public static bool HasFrame(IntPtr h,bool selected) {
        if(!IsWindowVisible(h))return false;
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return false;
            var scale=GetDpiForWindow(h)/96.0;
            if(WindowFromPoint(new Point{X=r.Left+(int)(24*scale),Y=r.Top+(int)(50*scale)})!=h)return false;
            var dc=GetDC(IntPtr.Zero);if(dc==IntPtr.Zero)return false;
            try {
                int count=0;
                for(int i=36;i<=57;i+=3) for(int j=7;j<=10;j++) {
                    var col=GetPixel(dc,r.Left+(int)(j*scale),r.Top+(int)(i*scale));
                    if((col&0x00ffffff)==0x003f91d9)count++;
                }
                return selected ? count>=2 : count==0;
            } finally {ReleaseDC(IntPtr.Zero,dc);}
        } finally {if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old);}
    }
    public static bool SearchClick(IntPtr h) {
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return false;
            var scale=GetDpiForWindow(h)/96.0;
            var p=new Point{X=r.Left+(int)(100*scale),Y=r.Bottom-(int)(23*scale)};
            if(WindowFromPoint(p)!=h||!SetCursorPos(p.X,p.Y))return false;
            System.Threading.Thread.Sleep(180);
            mouse_event(2,0,0,0,UIntPtr.Zero);System.Threading.Thread.Sleep(60);
            mouse_event(4,0,0,0,UIntPtr.Zero);return true;
        } finally {if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old);}
    }
    static Input Key(ushort v,uint f) {return new Input{type=1,vk=v,flags=f};}
    public static void WinV() {Send(new[]{Key(0x5b,0),Key(0x56,0),Key(0x56,2),Key(0x5b,2)});}
    public static void Type(string value) {
        var keys=new Input[value.Length*2];int j=0;
        foreach(var c in value){keys[j++]=new Input{type=1,scan=c,flags=4};keys[j++]=new Input{type=1,scan=c,flags=6};}
        Send(keys);
    }
    static void Send(Input[] keys) {
        if(SendInput((uint)keys.Length,keys,40)!=keys.Length)throw new Exception("SendInput failed");
    }
}
'@

if ($Mode -eq 'Check') {
    'PASS: compiled desktop pixel, Win+V and process measurement helpers; no input sent.'
    return
}
if (Get-Process -Name 'ClipRust*' -ErrorAction SilentlyContinue) {
    throw 'ClipRust already running. Measure mode will not stop an existing instance.'
}

function Wait-Condition([scriptblock]$Condition,[int]$TimeoutMs,[string]$Name) {
    $wait = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 8
    } while ($wait.ElapsedMilliseconds -lt $TimeoutMs)
    throw "$Name timeout >= $TimeoutMs ms"
}
function Read-Process([int]$ProcessId) {
    $proc = Get-Process -Id $ProcessId -ErrorAction Stop
    [ordered]@{
        WorkingSetBytes = $proc.WorkingSet64
        PrivateBytes = $proc.PrivateMemorySize64
        CpuMilliseconds = $proc.TotalProcessorTime.TotalMilliseconds
    }
}
$si = [Diagnostics.ProcessStartInfo]::new((Resolve-Path $Executable).Path)
$si.UseShellExecute = $false
$si.Environment['APPDATA'] = $roaming
$si.Environment['LOCALAPPDATA'] = $local
$result = [ordered]@{
    RecordedAt = (Get-Date).ToString('o')
    Records = $Count
    SHA256 = (Get-FileHash -LiteralPath $si.FileName).Hash
    HiddenTargetSeconds = $HiddenSeconds
}
$out = Join-Path $case 'measurement.json'
$fixture = $null
if ($Mode -eq 'Search') {
    if (!(Test-Path -LiteralPath $out)) { throw 'Measure must record all non-search data first.' }
    $old = Get-Content -LiteralPath $out -Raw | ConvertFrom-Json -AsHashtable
    foreach ($field in 'FirstFrameMilliseconds','Visible','Hidden','HiddenCpuDeltaMilliseconds','SummonMilliseconds') {
        if (!$old.Contains($field)) { throw "Missing prior field: $field" }
    }
    if ($old.SHA256 -ne $result.SHA256 -or $old.Records -ne $Count) { throw 'Previous measurement differs.' }
    $result = $old
    $result.Remove('Error')
}
try {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $fixture = [Diagnostics.Process]::Start($si)
    if ($Mode -eq 'Search') {
        $result['SearchProcessId'] = $fixture.Id
    } else {
        $result['ProcessId'] = $fixture.Id
    }
    Wait-Condition { [ClipPerf]::HasInitialFrame([ClipPerf]::Window($fixture.Id)) } 15000 'First painted frame'
    $hwnd = [ClipPerf]::Window($fixture.Id)
    if ($Mode -eq 'Measure') {
    $result['FirstFrameMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    Start-Sleep -Milliseconds 700
    $result['Visible'] = Read-Process $fixture.Id
    "Visible snapshot: $($result.Visible | ConvertTo-Json -Compress)" | Write-Host
    [ClipPerf]::WinV()
    Wait-Condition { ![ClipPerf]::IsWindowVisible($hwnd) } 3000 'Win+V hide'
    $start = Read-Process $fixture.Id
    $hidden = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $HiddenSeconds
    if ([ClipPerf]::IsWindowVisible($hwnd)) { throw 'Fixture became visible during idle measurement.' }
    $result['Hidden'] = Read-Process $fixture.Id
    $result['HiddenElapsedMilliseconds'] = [Math]::Round($hidden.Elapsed.TotalMilliseconds,2)
    $result['HiddenCpuDeltaMilliseconds'] = $result.Hidden.CpuMilliseconds - $start.CpuMilliseconds
    "Idle snapshot: $($result.Hidden | ConvertTo-Json -Compress)" | Write-Host
    $timer.Restart()
    [ClipPerf]::WinV()
    Wait-Condition { [ClipPerf]::HasFrame($hwnd,$true) } 5000 'Win+V painted frame'
    $result['SummonMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    }
    if (![ClipPerf]::SearchClick($hwnd)) { throw 'Could not click verified search control.' }
    Wait-Condition { [ClipPerf]::GetForegroundWindow() -eq $hwnd } 2500 'Search control focus'
    if (![ClipPerf]::HasFrame($hwnd,$true)) { throw 'Selection stripe vanished before typing.' }
    $timer.Restart()
    [ClipPerf]::Type($query)
    Wait-Condition { [ClipPerf]::HasFrame($hwnd,$false) } 5000 'Visible empty search result'
    $result['SearchMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    $result['SearchQuery'] = $query
    $result['Success'] = $true
} catch {
    $result['Success'] = $false
    $result['Error'] = $_.Exception.Message
    throw
} finally {
    $result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $out -Encoding utf8
    $result | ConvertTo-Json -Depth 5
    if ($fixture -and !$fixture.HasExited) {
        if ($HoldSeconds -gt 0) { Start-Sleep -Seconds $HoldSeconds }
        $null = $fixture.CloseMainWindow()
        if (!$fixture.WaitForExit(2000)) {
            $fixture.Kill()
            $null = $fixture.WaitForExit(3000)
        }
    }
}

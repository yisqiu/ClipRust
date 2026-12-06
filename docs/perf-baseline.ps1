#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Seed','Check','Measure','Search','SearchOnly','Idle','Visible','Interaction','Final')][string]$Mode = 'Seed',
    [ValidateSet(5000,100000)][int]$Count = 5000,
    [string]$FixtureRoot = (Join-Path (Split-Path $PSScriptRoot) 'dist\perf-fixtures'),
    [string]$Executable = (Join-Path (Split-Path $PSScriptRoot) 'dist\ClipRust-v0.1.10.exe'),
    [ValidateRange(60,600)][int]$HiddenSeconds = 60,
    [ValidateRange(0,300)][int]$HoldSeconds = 0,
    [ValidateRange(5,180)][int]$VisibleIdleSeconds = 65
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
    [DllImport("gdi32")] static extern IntPtr CreateCompatibleDC(IntPtr h);
    [DllImport("gdi32")] static extern IntPtr CreateCompatibleBitmap(IntPtr h,int width,int height);
    [DllImport("gdi32")] static extern IntPtr SelectObject(IntPtr h,IntPtr obj);
    [DllImport("gdi32")] static extern bool DeleteObject(IntPtr obj);
    [DllImport("gdi32")] static extern bool DeleteDC(IntPtr h);
    [DllImport("gdi32")] static extern bool BitBlt(IntPtr dst,int x,int y,int w,int h,IntPtr src,int sx,int sy,uint op);
    [DllImport("gdi32")] static extern int GetDIBits(IntPtr h,IntPtr bitmap,uint start,uint lines,[Out] byte[] pixels,[In,Out] int[] header,uint usage);

    public static bool HasFrameFast(IntPtr h,bool selected) {
        if(!IsWindowVisible(h))return false;
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return false;
            var scale=GetDpiForWindow(h)/96.0;
            if(WindowFromPoint(new Point{X=r.Left+(int)(24*scale),Y=r.Top+(int)(50*scale)})!=h)return false;
            var dc=GetDC(IntPtr.Zero);
            if(dc==IntPtr.Zero)return false;
            IntPtr memory=IntPtr.Zero, bitmap=IntPtr.Zero, saved=IntPtr.Zero;
            try {
                int left=(int)(7*scale), top=(int)(36*scale);
                int width=(int)(10*scale)-left+1, height=(int)(57*scale)-top+1;
                memory=CreateCompatibleDC(dc); bitmap=CreateCompatibleBitmap(dc,width,height);
                if(memory==IntPtr.Zero || bitmap==IntPtr.Zero)return false;
                saved=SelectObject(memory,bitmap);
                if(saved==IntPtr.Zero || saved==new IntPtr(-1)){saved=IntPtr.Zero;return false;}
                if(!BitBlt(memory,0,0,width,height,dc,r.Left+left,r.Top+top,0x00CC0020))return false;
                SelectObject(memory,saved);saved=IntPtr.Zero;
                var pixels=new byte[width*height*4];
                var header=new int[11];header[0]=40;header[1]=width;header[2]=-height;header[3]=1|(32<<16);
                if(GetDIBits(dc,bitmap,0,(uint)height,pixels,header,0)!=height)return false;
                int count=0;
                for(int i=36;i<=57;i+=3) for(int j=7;j<=10;j++) {
                    int off=(((int)(i*scale)-top)*width+(int)(j*scale)-left)*4;
                    if(pixels[off]==0x3f && pixels[off+1]==0x91 && pixels[off+2]==0xd9)count++;
                }
                return selected ? count>=2 : count==0;
            } finally {
                if(saved!=IntPtr.Zero)SelectObject(memory,saved);
                if(bitmap!=IntPtr.Zero)DeleteObject(bitmap);
                if(memory!=IntPtr.Zero)DeleteDC(memory);
                ReleaseDC(IntPtr.Zero,dc);
            }
        } finally {if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old);}
    }
    [DllImport("kernel32",SetLastError=true)]
    public static extern bool QueryProcessCycleTime(IntPtr process,out ulong cycles);
    [DllImport("user32.dll",EntryPoint="GetWindowLongPtrW")]
    static extern IntPtr GetWindowLongPtr(IntPtr window,int index);
    [DllImport("user32")] static extern IntPtr GetAncestor(IntPtr window,uint flags);
    [DllImport("user32")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr FindWindowW(string cls,string title);
    [StructLayout(LayoutKind.Sequential)]
    struct TrayId { public uint size; public IntPtr window; public uint id; public Guid guid; }
    [DllImport("shell32")] static extern int Shell_NotifyIconGetRect(ref TrayId id,out Rect rect);
    public static int TrayStatus(uint pid) {
        var window=FindWindowW("ClipRust.TrayMessageWindow",null);
        uint owner;
        if(window==IntPtr.Zero || GetWindowThreadProcessId(window,out owner)==0 || owner!=pid)return -1;
        var id=new TrayId{size=(uint)Marshal.SizeOf(typeof(TrayId)),window=window,id=1};
        Rect rect;return Shell_NotifyIconGetRect(ref id,out rect);
    }
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr FindWindowExW(IntPtr parent,IntPtr after,string cls,string title);
    [DllImport("user32")] static extern bool PostMessageW(IntPtr h,uint msg,IntPtr w,IntPtr l);
    [DllImport("user32")] static extern IntPtr SendMessageW(IntPtr h,uint msg,IntPtr w,IntPtr l);
    [DllImport("user32")] static extern int GetMenuItemCount(IntPtr menu);
    [DllImport("user32")] static extern bool GetMenuItemRect(IntPtr window,IntPtr menu,uint item,out Rect rect);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetMenuStringW(IntPtr menu,uint item,StringBuilder text,int max,uint flags);
    public static bool SelectTrayShow(uint pid) {
        var tray=FindWindowW("ClipRust.TrayMessageWindow",null);
        uint owner;
        if(tray==IntPtr.Zero || GetWindowThreadProcessId(tray,out owner)==0 || owner!=pid)return false;
        if(!PostMessageW(tray,0x801f,IntPtr.Zero,new IntPtr(0x007b)))return false;
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            for(int n=0;n<18;n++) {
                var popup=IntPtr.Zero;
                while((popup=FindWindowExW(IntPtr.Zero,popup,"#32768",null))!=IntPtr.Zero) {
                    if(GetWindowThreadProcessId(popup,out owner)==0 || owner!=pid)continue;
                    var menu=SendMessageW(popup,0x01e1,IntPtr.Zero,IntPtr.Zero);
                    if(menu==IntPtr.Zero)continue;
                    int count=GetMenuItemCount(menu);
                    for(uint index=0;index<count;index++) {
                        var text=new StringBuilder(80);
                        if(GetMenuStringW(menu,index,text,text.Capacity,0x0400)==0)continue;
                        var title=text.ToString();
                        if(title!="\u663e\u793a" && title!="Show")continue;
                        Rect range;if(!GetMenuItemRect(IntPtr.Zero,menu,index,out range))continue;
                        var point=new Point{X=(range.Left+range.Right)/2,Y=(range.Top+range.Bottom)/2};
                        if(WindowFromPoint(point)!=popup || !SetCursorPos(point.X,point.Y))continue;
                        mouse_event(2,0,0,0,UIntPtr.Zero);
                        System.Threading.Thread.Sleep(40);
                        mouse_event(4,0,0,0,UIntPtr.Zero);
                        return true;
                    }
                }
                System.Threading.Thread.Sleep(40);
            }
            return false;
        } finally { if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old); }
    }
    public static string ExtendedStyle(IntPtr h) {
        return "0x"+GetWindowLongPtr(h,-20).ToInt64().ToString("X");
    }
    public static string[] EdgeColors(IntPtr h) {
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return new string[0];
            var dc=GetDC(IntPtr.Zero);if(dc==IntPtr.Zero)return new string[0];
            try {
                var colors=new string[5];
                for(int i=0;i<colors.Length;i++) {
                    uint bgr=GetPixel(dc,r.Left+i,(r.Top+r.Bottom)/2);
                    colors[i]="#"+(bgr&0xff).ToString("X2")+((bgr>>8)&0xff).ToString("X2")+((bgr>>16)&0xff).ToString("X2");
                }
                return colors;
            } finally { ReleaseDC(IntPtr.Zero,dc); }
        } finally { if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old); }
    }
    public static bool FocusFixture(IntPtr h) {
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return false;
            var p=new Point{X=(r.Left+r.Right)/2,Y=(r.Top+r.Bottom)/2};
            var child=WindowFromPoint(p);
            if((child!=h && GetAncestor(child,2)!=h) || !SetCursorPos(p.X,p.Y))return false;
            mouse_event(2,0,0,0,UIntPtr.Zero);
            System.Threading.Thread.Sleep(50);
            mouse_event(4,0,0,0,UIntPtr.Zero);
            return true;
        } finally { if(old!=IntPtr.Zero)SetThreadDpiAwarenessContext(old); }
    }
    public static bool CloseClick(IntPtr h) {
        var old=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;if(!GetWindowRect(h,out r))return false;
            var scale=GetDpiForWindow(h)/96.0;
            var p=new Point{X=r.Right-(int)(20*scale),Y=r.Top+(int)(16*scale)};
            if(WindowFromPoint(p)!=h || !SetCursorPos(p.X,p.Y))return false;
            System.Threading.Thread.Sleep(180);
            mouse_event(2,0,0,0,UIntPtr.Zero);
            System.Threading.Thread.Sleep(50);
            mouse_event(4,0,0,0,UIntPtr.Zero);
            return true;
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

function Wait-Condition([scriptblock]$Condition,[int]$TimeoutMs,[string]$Name,[int]$PollMilliseconds=8) {
    $wait = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds $PollMilliseconds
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
if ($Mode -in 'SearchOnly','Final') { $si.Environment['CLIPRUST_PERF_TRACE'] = '1' }
if ($Mode -eq 'Idle') { $si.Environment['CLIPRUST_PERF_FRAMES'] = '1' }
$result = [ordered]@{
    RecordedAt = (Get-Date).ToString('o')
    Records = $Count
    SHA256 = (Get-FileHash -LiteralPath $si.FileName).Hash
    HiddenTargetSeconds = $HiddenSeconds
}
$out = Join-Path $case $(if ($Mode -eq 'SearchOnly') { 'search-only.json' } elseif ($Mode -eq 'Idle') { 'idle.json' } elseif ($Mode -eq 'Visible') { 'visible.json' } elseif ($Mode -eq 'Interaction') { 'interaction.json' } elseif ($Mode -eq 'Final') { 'final.json' } else { 'measurement.json' })
$fixture = $null
$owner = $null
$other = $null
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
    $foregroundBefore = [ClipPerf]::GetForegroundWindow()
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $fixture = [Diagnostics.Process]::Start($si)
    if ($Mode -eq 'Search') {
        $result['SearchProcessId'] = $fixture.Id
    } else {
        $result['ProcessId'] = $fixture.Id
    }
    Wait-Condition { [ClipPerf]::HasInitialFrame([ClipPerf]::Window($fixture.Id)) } 15000 'First painted frame'
    $hwnd = [ClipPerf]::Window($fixture.Id)
    if ($Mode -eq 'Visible') {
        $result['FirstFrameMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
        Start-Sleep -Seconds 2
        $result['Samples'] = @(1..7 | ForEach-Object {
            if (![ClipPerf]::IsWindowVisible($hwnd)) { throw 'Visible memory sample lost its window.' }
            $memory = Read-Process $fixture.Id
            if ($_ -lt 7) { Start-Sleep -Milliseconds 250 }
            $memory
        })
        $result['WorkingSetMedianBytes'] = ($result.Samples.WorkingSetBytes | Sort-Object)[3]
        $result['PrivateMedianBytes'] = ($result.Samples.PrivateBytes | Sort-Object)[3]
        $result['ExtendedStyle'] = [ClipPerf]::ExtendedStyle($hwnd)
        $result['VisibleEdgePixels'] = [ClipPerf]::EdgeColors($hwnd)
        $result['TrayRegistrationStatus'] = [ClipPerf]::TrayStatus($fixture.Id)
        $result['ForegroundUnchanged'] = [ClipPerf]::GetForegroundWindow() -eq $foregroundBefore
        $result['Success'] = $true
        return
    }
    if ($Mode -eq 'Interaction') {
        Add-Type -AssemblyName System.Windows.Forms
        $owner = [Windows.Forms.Form]::new()
        $other = [Windows.Forms.Form]::new()
        $owner.Text = 'ClipRust P7 Synthetic Owner'
        $other.Text = 'ClipRust P7 Synthetic Foreground Switch'
        foreach ($form in $owner,$other) {
            $form.StartPosition = 'Manual'
            $form.Size = [Drawing.Size]::new(330,170)
            $field = [Windows.Forms.TextBox]::new()
            $field.Text = 'Synthetic test only'
            $field.Dock = 'Fill'
            $form.Controls.Add($field)
        }
        $owner.Location = [Drawing.Point]::new(65,90)
        $other.Location = [Drawing.Point]::new(440,90)
        $owner.Show()
        $other.Show()
        [Windows.Forms.Application]::DoEvents()
        if (![ClipPerf]::CloseClick($hwnd)) { throw 'Failed to click ClipRust close button.' }
        Wait-Condition { ![ClipPerf]::IsWindowVisible($hwnd) } 2500 'Interaction close button hide'
        if (![ClipPerf]::FocusFixture($owner.Handle)) { throw 'Could not focus the synthetic owner.' }
        [Windows.Forms.Application]::DoEvents()
        Wait-Condition { [ClipPerf]::GetForegroundWindow() -eq $owner.Handle } 2500 'Fixture foreground'
        [ClipPerf]::WinV()
        Wait-Condition { [ClipPerf]::IsWindowVisible($hwnd) } 3000 'Interaction Win+V'
        $result['WinVNonActivating'] = [ClipPerf]::GetForegroundWindow() -eq $owner.Handle
        if (!$result.WinVNonActivating) { throw 'Win+V changed the foreground window.' }
        $result['TrayRegistrationStatus'] = [ClipPerf]::TrayStatus($fixture.Id)
        if ($result.TrayRegistrationStatus -ne 0) { throw 'Notification icon registration could not be verified.' }
        [void][ClipPerf]::SetForegroundWindow($other.Handle)
        [Windows.Forms.Application]::DoEvents()
        Wait-Condition { [ClipPerf]::GetForegroundWindow() -eq $other.Handle } 2500 'Foreground program changed'
        Wait-Condition { ![ClipPerf]::IsWindowVisible($hwnd) } 2500 'Foreground event hid passive ClipRust'
        $result['ForegroundEventHidWindow'] = $true
        if (![ClipPerf]::SelectTrayShow($fixture.Id)) { throw 'Native tray menu Show action could not be delivered.' }
        Wait-Condition { [ClipPerf]::IsWindowVisible($hwnd) } 2500 'Tray Show brought back the window'
        $result['TrayShowRestoredWindow'] = $true
        $result['Success'] = $true
        return
    }
    if ($Mode -eq 'Idle') {
        function Read-IdleInterval([int]$seconds, [bool]$expectVisible) {
            if ([ClipPerf]::IsWindowVisible($hwnd) -ne $expectVisible) { throw 'Unexpected visibility before idle sample.' }
            $before = Read-Process $fixture.Id
            $first = [DateTimeOffset]::UtcNow
            $cyclesBefore = 0UL
            if (![ClipPerf]::QueryProcessCycleTime($fixture.Handle, [ref]$cyclesBefore)) { throw 'Could not sample process cycles.' }
            Start-Sleep -Seconds $seconds
            $cyclesAfter = 0UL
            if (![ClipPerf]::QueryProcessCycleTime($fixture.Handle, [ref]$cyclesAfter)) { throw 'Could not read final process cycles.' }
            $last = [DateTimeOffset]::UtcNow
            $after = Read-Process $fixture.Id
            if ([ClipPerf]::IsWindowVisible($hwnd) -ne $expectVisible) { throw 'Unexpected visibility after idle sample.' }
            $updates = @(Get-ChildItem -LiteralPath (Join-Path $roaming 'ClipRust') -Filter 'cliprust.log.*' -File |
                ForEach-Object { Get-Content -LiteralPath $_.FullName -Tail 20000 } |
                ForEach-Object {
                    if ($_ -match '^(\S+)\s+INFO\s+.*?: P4 UI update visible=') {
                        $stamp = [DateTimeOffset]::Parse($Matches[1])
                        if ($stamp -ge $first -and $stamp -le $last) { $stamp }
                    }
                })
            $busiest = 0
            for ($n=0; $n -lt $updates.Count; $n++) {
                $bin = 1
                while ($n+$bin -lt $updates.Count -and ($updates[$n+$bin]-$updates[$n]).TotalSeconds -lt 1) { $bin++ }
                $busiest = [Math]::Max($busiest,$bin)
                if ($busiest -gt 20) { break }
            }
            [ordered]@{
                StartedAt=$first.ToString('o'); StoppedAt=$last.ToString('o')
                ElapsedMilliseconds=[math]::Round(($last-$first).TotalMilliseconds,2)
                CpuDeltaMilliseconds=$after.CpuMilliseconds-$before.CpuMilliseconds
                CyclesDelta=$cyclesAfter-$cyclesBefore
                Updates=$updates.Count; MaxUpdatesInOneSecond=$busiest
                WorkingSetBytes=$after.WorkingSetBytes; PrivateBytes=$after.PrivateBytes
            }
        }
        Start-Sleep -Seconds 2
        $result['VisibleIdle'] = Read-IdleInterval $VisibleIdleSeconds $true
        if (![ClipPerf]::CloseClick($hwnd)) { throw 'Could not click verified close button.' }
        Wait-Condition { ![ClipPerf]::IsWindowVisible($hwnd) } 2500 'Close button hide'
        Start-Sleep -Seconds 2
        $result['HiddenIdle'] = Read-IdleInterval $HiddenSeconds $false
        try {
            [ClipPerf]::WinV()
            Wait-Condition { [ClipPerf]::HasFrameFast($hwnd,$true) } 2500 'Win+V after idle'
            $result['SummonAfterIdle'] = $true
        } catch {
            $result['SummonAfterIdle'] = $false
            $result['SummonError'] = $_.Exception.Message
        }
        $result['Success'] = $true
        return
    }
    if ($Mode -eq 'Final') {
        $result['FirstFrameMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
        Start-Sleep -Milliseconds 700
        $result['Visible'] = Read-Process $fixture.Id
        if (![ClipPerf]::CloseClick($hwnd)) { throw 'Could not click verified close button.' }
        Wait-Condition { ![ClipPerf]::IsWindowVisible($hwnd) } 2500 'Final benchmark hide'
        $hiddenClock = [Diagnostics.Stopwatch]::StartNew()
        $hiddenAt = [DateTimeOffset]::UtcNow
        $start = Read-Process $fixture.Id
        $cyclesStart = 0UL
        if (![ClipPerf]::QueryProcessCycleTime($fixture.Handle,[ref]$cyclesStart)) { throw 'Initial hidden cycles unavailable.' }
        Start-Sleep -Milliseconds 27000
        $result['Hidden27Seconds'] = Read-Process $fixture.Id
        Start-Sleep -Milliseconds 7000
        $result['Hidden34Seconds'] = Read-Process $fixture.Id
        $remaining = ($HiddenSeconds * 1000) - $hiddenClock.Elapsed.TotalMilliseconds
        if ($remaining -gt 0) { Start-Sleep -Milliseconds ([int][Math]::Ceiling($remaining)) }
        if ([ClipPerf]::IsWindowVisible($hwnd)) { throw 'Fixture became visible during the hidden interval.' }
        $result['Hidden'] = Read-Process $fixture.Id
        $result['HiddenElapsedMilliseconds'] = [Math]::Round($hiddenClock.Elapsed.TotalMilliseconds,2)
        $result['HiddenCpuDeltaMilliseconds'] = $result.Hidden.CpuMilliseconds - $start.CpuMilliseconds
        $cyclesEnd = 0UL
        if (![ClipPerf]::QueryProcessCycleTime($fixture.Handle,[ref]$cyclesEnd)) { throw 'Final hidden cycles unavailable.' }
        $result['HiddenCyclesDelta'] = $cyclesEnd - $cyclesStart
        $trimCount = @(Get-Content -LiteralPath (Join-Path $roaming 'ClipRust/lifecycle.log') -Tail 500 |
            Where-Object { $_ -match ('session='+$fixture.Id+'-\d+ working_set_trimmed$') } |
            Where-Object { $_ -match '^unix_ms=(\d+)' -and [long]$Matches[1] -ge $hiddenAt.ToUnixTimeMilliseconds() }).Count
        $result['WorkingSetTrimEvents'] = $trimCount
        $timer.Restart()
        [ClipPerf]::WinV()
        Wait-Condition { [ClipPerf]::HasFrameFast($hwnd,$true) } 3000 'Win+V rendered result' 1
        $result['SummonMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    }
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
    $result['SearchSentAt'] = [DateTimeOffset]::UtcNow.ToString('o')
    [ClipPerf]::Type($query)
    $result['SearchInputSendMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    if ($Mode -in 'SearchOnly','Final') {
        $result['SearchPixelProbe'] = 'BitBlt'
        Wait-Condition { [ClipPerf]::HasFrameFast($hwnd,$false) } 5000 'Visible empty search result' 1
    } else {
        Wait-Condition { [ClipPerf]::HasFrame($hwnd,$false) } 5000 'Visible empty search result'
    }
    $result['SearchObservedAt'] = [DateTimeOffset]::UtcNow.ToString('o')
    $result['SearchMilliseconds'] = [Math]::Round($timer.Elapsed.TotalMilliseconds,2)
    if ($Mode -in 'SearchOnly','Final') {
        $from = [DateTimeOffset]::Parse($result.SearchSentAt)
        $observed = [DateTimeOffset]::Parse($result.SearchObservedAt)
        $dispatch = $null
        $apply = $null
        $trace = Join-Path $roaming 'ClipRust'
        # The asynchronous logger can flush after the desktop probe has returned.
        $logWait = [Diagnostics.Stopwatch]::StartNew()
        do {
            foreach ($event in (Get-ChildItem -LiteralPath $trace -Filter 'cliprust.log.*' -File |
                Sort-Object Name | ForEach-Object { Get-Content -LiteralPath $_.FullName -Tail 50 })) {
                if ($event -notmatch '^(\S+)\s+INFO\s+.*?: (search debounce dispatched|background search applied)\b') { continue }
                $time = [DateTimeOffset]::Parse($Matches[1])
                if ($time -lt $from -or $time -gt $observed) { continue }
                if ($Matches[2] -eq 'search debounce dispatched') { $dispatch = $time }
                elseif ($null -ne $dispatch -and $time -ge $dispatch) { $apply = $time }
            }
            if ($null -eq $apply) { Start-Sleep -Milliseconds 15 }
        } until ($null -ne $apply -or $logWait.ElapsedMilliseconds -ge 350)
        if ($null -ne $apply -and $null -ne $dispatch) {
            $result['SearchSubmitToApplyMilliseconds'] = [Math]::Round(($apply - $dispatch).TotalMilliseconds,2)
            $result['SearchSubmitToScreenMilliseconds'] = [Math]::Round(($observed - $dispatch).TotalMilliseconds,2)
            $result['SearchUnder50Milliseconds'] = ($observed - $dispatch).TotalMilliseconds -lt 50
        }
    }
    $result['SearchQuery'] = $query
    $result['Success'] = $true
} catch {
    $result['Success'] = $false
    $result['Error'] = $_.Exception.Message
    throw
} finally {
    if ($owner) { $owner.Dispose() }
    if ($other) { $other.Dispose() }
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

#Requires -Version 7.0
param([string]$Directory = (Join-Path (Split-Path $PSScriptRoot) 'dist\perf-p7'))
Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ClipAlpha {
 [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left,Top,Right,Bottom; }
 [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
 [DllImport("user32")] public static extern bool GetWindowRect(IntPtr hwnd,out Rect rect);
 [DllImport("user32")] public static extern bool SetWindowPos(IntPtr hwnd,IntPtr after,int x,int y,int w,int h,uint flags);
 [DllImport("user32")] static extern IntPtr GetDC(IntPtr h);
 [DllImport("user32")] static extern int ReleaseDC(IntPtr h,IntPtr dc);
 [DllImport("gdi32")] static extern uint GetPixel(IntPtr dc,int x,int y);
 [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr FindWindowW(string cls,string title);
 [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr hwnd,out uint id);
 public static IntPtr Find(uint pid) {
  var h=FindWindowW(null,"ClipRust P7 Alpha Probe");
  uint owner;return h!=IntPtr.Zero && GetWindowThreadProcessId(h,out owner)!=0 && owner==pid ? h : IntPtr.Zero;
 }
 public static string ColorAt(int x,int y) {
  var dc=GetDC(IntPtr.Zero);
  if(dc==IntPtr.Zero)return "unavailable";
  try{var b=GetPixel(dc,x,y);return "#"+(b&255).ToString("X2")+((b>>8)&255).ToString("X2")+((b>>16)&255).ToString("X2");}
  finally{ReleaseDC(IntPtr.Zero,dc);}
 }
}
'@
$prior=[ClipAlpha]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
$panel=[Windows.Forms.Form]::new()
$panel.Text='ClipRust P7 Synthetic Alpha Backdrop'
$panel.FormBorderStyle='None'; $panel.StartPosition='Manual'
$panel.Location=[Drawing.Point]::new(600,180); $panel.ClientSize=[Drawing.Size]::new(420,275)
$panel.BackColor=[Drawing.Color]::FromArgb(50,100,200); $panel.TopMost=$true
$results=@()
try{
 $panel.Show(); [Windows.Forms.Application]::DoEvents()
 $back=[ClipAlpha+Rect]::new()
 if(![ClipAlpha]::GetWindowRect($panel.Handle,[ref]$back)){throw 'Synthetic backdrop HWND missing'}
 foreach($backend in 'wgpu','glow'){
  $exe=Join-Path (Split-Path $Directory) "P7-Alpha-$backend.exe"
  $p=$null
  try{
   $p=Start-Process -FilePath $exe -PassThru
   $until=(Get-Date).AddSeconds(10)
   do{
    [Windows.Forms.Application]::DoEvents()
    $hwnd=[ClipAlpha]::Find($p.Id)
    if($hwnd -eq 0){Start-Sleep -Milliseconds 60}
   }until($hwnd -ne 0 -or $p.HasExited -or (Get-Date) -ge $until)
   if($hwnd -eq 0){throw "No alpha probe window for $backend"}
   if(![ClipAlpha]::SetWindowPos($hwnd,[IntPtr]::new(-1),$back.Left+60,$back.Top+50,0,0,0x11)){throw 'Positioning probe failed'}
   [Windows.Forms.Application]::DoEvents();Start-Sleep -Milliseconds 550
   $r=[ClipAlpha+Rect]::new()
   if(![ClipAlpha]::GetWindowRect($hwnd,[ref]$r)){throw 'Probe bounds missing'}
   $y=[int](($r.Top+$r.Bottom)/2)
   $samples=[ordered]@{
    Renderer=$backend; Backdrop=[ClipAlpha]::ColorAt($r.Left-12,$y)
    TransparentMargin=[ClipAlpha]::ColorAt($r.Left+8,$y)
    OpaqueCenter=[ClipAlpha]::ColorAt([int](($r.Left+$r.Right)/2),$y)
    BorderPixels=@(12..32|ForEach-Object {[ClipAlpha]::ColorAt($r.Left+$_,$y)})
   }
   $samples['TransparencyPassed']=$samples.Backdrop -eq '#3264C8' -and $samples.TransparentMargin -eq $samples.Backdrop -and $samples.OpaqueCenter -eq '#111113'
   $samples['StrokeFound']=$samples.BorderPixels -contains '#D9913F'
   $bmp=[Drawing.Bitmap]::new($r.Right-$r.Left+32,$r.Bottom-$r.Top+32)
   try{
    $g=[Drawing.Graphics]::FromImage($bmp)
    try{$g.CopyFromScreen($r.Left-16,$r.Top-16,0,0,$bmp.Size)}finally{$g.Dispose()}
    $bmp.Save((Join-Path $Directory "alpha-$backend.png"),[Drawing.Imaging.ImageFormat]::Png)
   }finally{$bmp.Dispose()}
   $results+=$samples
   $samples|ConvertTo-Json -Compress
  }finally{
   if($p -and !$p.HasExited){$null=$p.CloseMainWindow();if(!$p.WaitForExit(1500)){$p.Kill();[void]$p.WaitForExit(2500)}}
  }
 }
}finally{
 $panel.Dispose()
 if($prior -ne 0){[void][ClipAlpha]::SetThreadDpiAwarenessContext($prior)}
 $results|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Directory 'alpha-results.json') -Encoding utf8
}

param([string]$Out)
Add-Type -ReferencedAssemblies System.Drawing @'
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
public static class UpsLogo {
  static PointF P(float x, float y, float s) { return new PointF(x * s, y * s); }
  public static void Draw(int size, string path) {
    using (var bmp = new Bitmap(size, size, PixelFormat.Format32bppArgb))
    using (var g = Graphics.FromImage(bmp)) {
      g.SmoothingMode = SmoothingMode.AntiAlias;
      g.PixelOffsetMode = PixelOffsetMode.HighQuality;
      g.Clear(Color.Transparent);
      float s = size / 256f;
      var badge = new RectangleF(8 * s, 8 * s, 240 * s, 240 * s);
      using (var b = new LinearGradientBrush(badge, Color.FromArgb(24, 30, 43), Color.FromArgb(10, 13, 20), 90f)) g.FillEllipse(b, badge);
      using (var p = new Pen(Color.FromArgb(46, 56, 78), Math.Max(1f, 6 * s))) g.DrawEllipse(p, badge);
      var arc = new RectangleF(38 * s, 38 * s, 180 * s, 180 * s);
      float w = Math.Max(2f, 22 * s);
      using (var track = new Pen(Color.FromArgb(42, 52, 72), w) { StartCap = LineCap.Round, EndCap = LineCap.Round }) g.DrawArc(track, arc, 135, 270);
      using (var grad = new LinearGradientBrush(new RectangleF(arc.X - w, arc.Y, arc.Width + 2 * w, arc.Height), Color.FromArgb(76, 201, 120), Color.FromArgb(79, 195, 247), 0f))
      using (var pen = new Pen(grad, w) { StartCap = LineCap.Round, EndCap = LineCap.Round }) g.DrawArc(pen, arc, 135, 205);
      var glow = new RectangleF(64 * s, 64 * s, 128 * s, 128 * s);
      using (var gp = new GraphicsPath()) {
        gp.AddEllipse(glow);
        using (var pg = new PathGradientBrush(gp) { CenterColor = Color.FromArgb(120, 79, 195, 247), SurroundColors = new[] { Color.FromArgb(0, 79, 195, 247) } }) g.FillEllipse(pg, glow);
      }
      PointF[] bolt = { P(124, 62, s), P(160, 62, s), P(140, 108, s), P(166, 108, s), P(104, 196, s), P(120, 130, s), P(94, 130, s) };
      using (var bb = new SolidBrush(Color.FromArgb(240, 250, 255))) g.FillPolygon(bb, bolt);
      bmp.Save(path, ImageFormat.Png);
    }
  }
}
'@
New-Item -ItemType Directory -Force $Out | Out-Null
foreach ($n in 16, 20, 24, 32, 40, 48, 64, 256) { [UpsLogo]::Draw($n, (Join-Path $Out "icon-$n.png")) }
"done"

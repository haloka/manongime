using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows.Forms;

internal enum InstallerMode
{
    Install,
    Upgrade,
    Repair,
    Uninstall
}

internal enum InstallerStage
{
    Ready,
    Running,
    Succeeded,
    Failed
}

internal sealed class InstallerUiResult
{
    internal bool Success = false;
    internal bool RebootScheduled = false;
    internal string Summary = null;
    internal string Detail = null;
    internal string LogPath = null;
    internal string LaunchExecutable = null;
    internal readonly List<string> Notes = new List<string>();
    internal readonly List<string> StaleUserApps = new List<string>();
    internal readonly List<string> StaleDllPaths = new List<string>();
    internal readonly List<int> StaleUserPids = new List<int>();
}

internal sealed class InstallerDialogOptions
{
    internal InstallerMode Mode;
    internal string ProductName = null;
    internal string Version = null;
    internal string InstalledVersionHint = null;
    internal bool AllowPreferenceSelection = false;
    internal ExistingUserAppearance ExistingAppearance = null;
    internal Func<InstallerUserChoice, Action<string>, InstallerUiResult> Execute = null;
}

internal sealed class SegmentedItem
{
    internal readonly string Title;
    internal readonly string Note;
    internal readonly bool AccentNote;

    internal SegmentedItem(string title, string note, bool accentNote)
    {
        Title = title;
        Note = note;
        AccentNote = accentNote;
    }
}

internal sealed class PillButton : Button
{
    internal Color FillColor;
    internal Color HoverColor;
    internal Color PressedColor;
    internal Color StrokeColor;
    internal Color LabelColor;
    internal bool ShowStroke;

    bool hovered;
    bool pressed;

    internal PillButton()
    {
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
        FlatStyle = FlatStyle.Flat;
        TabStop = true;
        Cursor = Cursors.Hand;
    }

    protected override void OnMouseEnter(EventArgs e)
    {
        hovered = true;
        Invalidate();
        base.OnMouseEnter(e);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        hovered = false;
        pressed = false;
        Invalidate();
        base.OnMouseLeave(e);
    }

    protected override void OnMouseDown(MouseEventArgs mevent)
    {
        if (mevent.Button == MouseButtons.Left) {
            pressed = true;
            Invalidate();
        }
        base.OnMouseDown(mevent);
    }

    protected override void OnMouseUp(MouseEventArgs mevent)
    {
        pressed = false;
        Invalidate();
        base.OnMouseUp(mevent);
    }

    protected override void OnPaint(PaintEventArgs pevent)
    {
        Graphics g = pevent.Graphics;
        InstallerDialog.ConfigureCrispGraphics(g);

        Color parentBg = Parent != null ? Parent.BackColor : BackColor;
        using (var clear = new SolidBrush(parentBg)) {
            g.FillRectangle(clear, ClientRectangle);
        }

        float dpiScale = InstallerDialog.ScaleForControl(this);
        float radius = 8f * dpiScale;
        float w = Math.Max(4f, Width);
        float h = Math.Max(4f, Height);

        Color bg = FillColor;
        if (!Enabled) bg = InstallerDialog.BlendColor(FillColor, parentBg, 0.55f);
        else if (pressed) bg = PressedColor;
        else if (hovered) bg = HoverColor;

        Color fg = Enabled ? LabelColor : InstallerDialog.BlendColor(LabelColor, parentBg, 0.45f);

        using (GraphicsPath fillPath = InstallerDialog.RoundedRectF(0.5f, 0.5f, w - 1f, h - 1f, radius))
        using (var fill = new SolidBrush(bg)) {
            g.FillPath(fill, fillPath);
            if (ShowStroke || (Focused && ShowFocusCues)) {
                Color border = Focused && ShowFocusCues ? StrokeColor : InstallerDialog.BlendColor(StrokeColor, parentBg, 0.08f);
                float strokeW = Focused && ShowFocusCues ? 1.5f * dpiScale : 1.0f * dpiScale;
                using (var pen = new Pen(border, strokeW)) {
                    g.DrawPath(pen, fillPath);
                }
            }
        }

        TextRenderer.DrawText(
            g,
            Text ?? "",
            Font,
            ClientRectangle,
            fg,
            TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix
        );
    }
}

internal sealed class FlatLinkButton : Control
{
    bool hovered;
    bool pressed;

    internal FlatLinkButton()
    {
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
        TabStop = true;
        Cursor = Cursors.Hand;
    }

    protected override void OnMouseEnter(EventArgs e)
    {
        hovered = true;
        Invalidate();
        base.OnMouseEnter(e);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        hovered = false;
        pressed = false;
        Invalidate();
        base.OnMouseLeave(e);
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        if (e.Button == MouseButtons.Left) {
            pressed = true;
            Invalidate();
        }
        base.OnMouseDown(e);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        pressed = false;
        Invalidate();
        base.OnMouseUp(e);
    }

    protected override void OnKeyDown(KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Enter || e.KeyCode == Keys.Space) {
            OnClick(EventArgs.Empty);
            e.Handled = true;
        }
        base.OnKeyDown(e);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        Graphics g = e.Graphics;
        InstallerDialog.ConfigureCrispGraphics(g);

        Color parentBg = Parent != null ? Parent.BackColor : InstallerDialog.ColorPageBg;
        using (var clear = new SolidBrush(parentBg)) {
            g.FillRectangle(clear, ClientRectangle);
        }

        Color fg = pressed ? InstallerDialog.ColorAccentPressed : (hovered ? InstallerDialog.ColorAccentPrimary : InstallerDialog.ColorTextSecondary);
        TextRenderer.DrawText(
            g,
            Text ?? "",
            Font,
            ClientRectangle,
            fg,
            TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix
        );

        if (Focused && ShowFocusCues) {
            float dpiScale = InstallerDialog.ScaleForControl(this);
            using (var pen = new Pen(InstallerDialog.ColorAccentPrimary, Math.Max(1f, dpiScale))) {
                pen.DashStyle = DashStyle.Dot;
                g.DrawRectangle(pen, 0, 0, Math.Max(1, Width - 1), Math.Max(1, Height - 1));
            }
        }
    }
}

internal sealed class SegmentedBar : Control
{
    SegmentedItem[] items = new SegmentedItem[0];
    int selectedIndex = 0;
    int hoverIndex = -1;
    Font regularFont;
    Font boldFont;
    Font noteFont;

    internal event EventHandler SelectedIndexChanged;

    internal SegmentedBar()
    {
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
        TabStop = true;
        Cursor = Cursors.Hand;
    }

    internal int SelectedIndex
    {
        get { return selectedIndex; }
        set
        {
            int next = value < 0 ? 0 : (items.Length > 0 && value >= items.Length ? items.Length - 1 : value);
            if (next != selectedIndex) {
                selectedIndex = next;
                Invalidate();
            }
        }
    }

    internal void SetItems(SegmentedItem[] newItems, int newSelectedIndex)
    {
        items = newItems ?? new SegmentedItem[0];
        selectedIndex = items.Length == 0 ? 0 : Math.Max(0, Math.Min(items.Length - 1, newSelectedIndex));
        hoverIndex = -1;
        Invalidate();
    }

    internal void SetFonts(Font regular, Font bold, Font note)
    {
        regularFont = regular;
        boldFont = bold;
        noteFont = note;
        Invalidate();
    }

    int HitIndex(int x)
    {
        if (items.Length == 0) return -1;
        float dpiScale = InstallerDialog.ScaleForControl(this);
        float pad = 4f * dpiScale;
        float gap = 4f * dpiScale;
        float innerW = Math.Max(1f, Width - pad * 2f);
        float segW = (innerW - gap * (items.Length - 1)) / items.Length;
        for (int i = 0; i < items.Length; i++) {
            float sx = pad + i * (segW + gap);
            if (x >= sx && x <= sx + segW) return i;
        }
        return -1;
    }

    void PickIndex(int idx)
    {
        if (idx < 0 || idx >= items.Length || idx == selectedIndex) return;
        selectedIndex = idx;
        Invalidate();
        if (SelectedIndexChanged != null) SelectedIndexChanged(this, EventArgs.Empty);
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        int hit = HitIndex(e.X);
        if (hit != hoverIndex) {
            hoverIndex = hit;
            Invalidate();
        }
        base.OnMouseMove(e);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        if (hoverIndex != -1) {
            hoverIndex = -1;
            Invalidate();
        }
        base.OnMouseLeave(e);
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        if (e.Button == MouseButtons.Left) {
            Focus();
            PickIndex(HitIndex(e.X));
        }
        base.OnMouseDown(e);
    }

    protected override bool IsInputKey(Keys keyData)
    {
        if (keyData == Keys.Left || keyData == Keys.Right) return true;
        return base.IsInputKey(keyData);
    }

    protected override void OnKeyDown(KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Left && selectedIndex > 0) {
            PickIndex(selectedIndex - 1);
            e.Handled = true;
        }
        else if (e.KeyCode == Keys.Right && selectedIndex + 1 < items.Length) {
            PickIndex(selectedIndex + 1);
            e.Handled = true;
        }
        base.OnKeyDown(e);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        Graphics g = e.Graphics;
        InstallerDialog.ConfigureCrispGraphics(g);

        Color parentBg = Parent != null ? Parent.BackColor : InstallerDialog.ColorPageBg;
        using (var clear = new SolidBrush(parentBg)) {
            g.FillRectangle(clear, ClientRectangle);
        }

        float dpiScale = InstallerDialog.ScaleForControl(this);
        float outerRadius = 10f * dpiScale;
        float innerRadius = 7f * dpiScale;
        float pad = 4f * dpiScale;
        float gap = 4f * dpiScale;

        using (GraphicsPath trackPath = InstallerDialog.RoundedRectF(0f, 0f, Width, Height, outerRadius))
        using (var trackBrush = new SolidBrush(InstallerDialog.ColorTrackBg)) {
            g.FillPath(trackBrush, trackPath);
        }

        if (items.Length == 0) return;

        float innerW = Math.Max(4f, Width - pad * 2f);
        float segW = (innerW - gap * (items.Length - 1)) / items.Length;
        float segH = Math.Max(4f, Height - pad * 2f);

        Font rf = regularFont ?? Font;
        Font bf = boldFont ?? Font;
        Font nf = noteFont ?? rf;

        for (int i = 0; i < items.Length; i++) {
            SegmentedItem item = items[i];
            float sx = pad + i * (segW + gap);
            float sy = pad;
            bool selected = i == selectedIndex;
            bool hovered = i == hoverIndex && !selected;

            if (selected) {
                using (GraphicsPath segPath = InstallerDialog.RoundedRectF(sx + 0.5f, sy + 0.5f, segW - 1f, segH - 1f, innerRadius))
                using (var segBrush = new SolidBrush(InstallerDialog.ColorSegActiveBg))
                using (var segPen = new Pen(InstallerDialog.ColorSegActiveBorder, 1f)) {
                    g.FillPath(segBrush, segPath);
                    g.DrawPath(segPen, segPath);
                }
            }
            else if (hovered) {
                using (GraphicsPath segPath = InstallerDialog.RoundedRectF(sx, sy, segW, segH, innerRadius))
                using (var hoverBrush = new SolidBrush(Color.FromArgb(0xEF, 0xEC, 0xE6))) {
                    g.FillPath(hoverBrush, segPath);
                }
            }

            Font titleFont = selected ? bf : rf;
            Color titleColor = selected ? InstallerDialog.ColorTextPrimary : InstallerDialog.ColorTextSecondary;
            Rectangle slotRect = new Rectangle((int)Math.Round(sx), (int)Math.Round(sy), (int)Math.Round(segW), (int)Math.Round(segH));

            if (String.IsNullOrEmpty(item.Note)) {
                TextRenderer.DrawText(
                    g,
                    item.Title,
                    titleFont,
                    slotRect,
                    titleColor,
                    TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis
                );
            }
            else {
                Size titleSize = TextRenderer.MeasureText(g, item.Title, titleFont, new Size(slotRect.Width, slotRect.Height), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
                Size noteSize = TextRenderer.MeasureText(g, item.Note, nf, new Size(slotRect.Width, slotRect.Height), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
                int textGap = (int)Math.Round(6f * dpiScale);
                int totalW = titleSize.Width + textGap + noteSize.Width;
                int startX = slotRect.Left + Math.Max(4, (slotRect.Width - totalW) / 2);

                Rectangle titleRect = new Rectangle(startX, slotRect.Top, titleSize.Width + 2, slotRect.Height);
                Rectangle noteRect = new Rectangle(startX + titleSize.Width + textGap, slotRect.Top, Math.Max(4, slotRect.Right - (startX + titleSize.Width + textGap) - 2), slotRect.Height);
                Color noteColor = item.AccentNote
                    ? InstallerDialog.ColorAccentText
                    : (selected ? InstallerDialog.ColorTextSecondary : InstallerDialog.ColorTextMuted);

                TextRenderer.DrawText(g, item.Title, titleFont, titleRect, titleColor, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding);
                TextRenderer.DrawText(g, item.Note, nf, noteRect, noteColor, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.EndEllipsis);
            }
        }

        if (Focused && ShowFocusCues) {
            using (GraphicsPath focusPath = InstallerDialog.RoundedRectF(1f, 1f, Width - 2f, Height - 2f, outerRadius))
            using (var focusPen = new Pen(InstallerDialog.ColorAccentPrimary, 1.4f * dpiScale)) {
                g.DrawPath(focusPen, focusPath);
            }
        }
    }
}

internal sealed class InstallerDialog : Form
{
    internal static readonly Color ColorPageBg = Color.FromArgb(0xF8, 0xF7, 0xF4);
    internal static readonly Color ColorSurfaceRecessed = Color.FromArgb(0xF0, 0xEE, 0xE9);
    internal static readonly Color ColorTrackBg = Color.FromArgb(0xE8, 0xE6, 0xE0);
    internal static readonly Color ColorTrackHover = Color.FromArgb(0xDF, 0xDC, 0xD5);
    internal static readonly Color ColorTrackPressed = Color.FromArgb(0xD5, 0xD2, 0xCA);
    internal static readonly Color ColorSegActiveBg = Color.FromArgb(0xFF, 0xFF, 0xFF);
    internal static readonly Color ColorSegActiveBorder = Color.FromArgb(0xD6, 0xD3, 0xCB);
    internal static readonly Color ColorBorderSubtle = Color.FromArgb(0xE3, 0xE0, 0xD8);
    internal static readonly Color ColorTextPrimary = Color.FromArgb(0x18, 0x18, 0x17);
    internal static readonly Color ColorTextSecondary = Color.FromArgb(0x64, 0x62, 0x5C);
    internal static readonly Color ColorTextMuted = Color.FromArgb(0x8A, 0x87, 0x80);
    internal static readonly Color ColorAccentPrimary = Color.FromArgb(0xD1, 0x47, 0x22);
    internal static readonly Color ColorAccentHover = Color.FromArgb(0xB8, 0x3A, 0x18);
    internal static readonly Color ColorAccentPressed = Color.FromArgb(0x9E, 0x30, 0x12);
    internal static readonly Color ColorAccentSoft = Color.FromArgb(0xFC, 0xEC, 0xE7);
    internal static readonly Color ColorAccentText = Color.FromArgb(0xB8, 0x3A, 0x18);
    internal static readonly Color ColorStatusOk = Color.FromArgb(0x19, 0x7B, 0x48);
    internal static readonly Color ColorStatusOkBg = Color.FromArgb(0xE3, 0xF6, 0xEC);
    internal static readonly Color ColorDangerPrimary = Color.FromArgb(0xC9, 0x3B, 0x2B);
    internal static readonly Color ColorDangerHover = Color.FromArgb(0xB2, 0x31, 0x22);
    internal static readonly Color ColorDangerPressed = Color.FromArgb(0x98, 0x27, 0x1A);
    internal static readonly Color ColorDangerSoft = Color.FromArgb(0xFD, 0xEC, 0xEB);
    internal static readonly Color ColorDangerBorder = Color.FromArgb(0xF2, 0xC6, 0xC2);
    internal static readonly Color ColorWarnText = Color.FromArgb(0x9A, 0x5B, 0x00);
    internal static readonly Color ColorWarnSoft = Color.FromArgb(0xFF, 0xF4, 0xDC);

    readonly InstallerDialogOptions options;
    readonly bool allowPreferenceSelection;
    readonly PillButton actionButton = new PillButton();
    readonly PillButton closeButton = new PillButton();
    readonly PillButton secondaryAction = new PillButton();
    readonly SegmentedBar orientBar = new SegmentedBar();
    readonly SegmentedBar sizeBar = new SegmentedBar();
    readonly SegmentedBar fontBar = new SegmentedBar();
    readonly FlatLinkButton logLink = new FlatLinkButton();
    readonly FlatLinkButton copyLink = new FlatLinkButton();
    readonly FlatLinkButton restartAppsLink = new FlatLinkButton();
    readonly string[] stepTitles;
    readonly List<string> staleUserApps = new List<string>();
    readonly List<string> staleDllPaths = new List<string>();
    readonly List<int> staleUserPids = new List<int>();

    bool restartingApps = false;
    bool hasKeepExistingOption = false;
    bool wenKaiInstalled = false;
    bool sourceHanInstalled = false;
    int selectedOrientation = 0;
    InstallerSizePreset selectedPreset = InstallerSizePreset.Standard;
    InstallerSizePreset recommendedPreset = InstallerSizePreset.Standard;
    InstallerFontChoice selectedFontChoice = InstallerFontChoice.LxgwWenKai;

    InstallerStage stage = InstallerStage.Ready;
    bool showPrimaryAction = true;
    bool showSecondaryAction = false;
    bool rebootScheduled;
    int activeStep = -1;
    int progressPercent;
    string badgeText;
    string headlineText;
    string statusMessage;
    string noteText;
    string lastLogPath;
    string launchExePath;
    string copyPayload;
    const int DesignClientWidth = 640;
    const int WmSize = 0x0005;
    const int SizeRestored = 0;
    const int WmDisplayChange = 0x007E;
    const int WmDpiChanged = 0x02E0;

    float uiScale = 1f;
    int windowDpi = 96;
    Rectangle activeWorkArea = new Rectangle(0, 0, 1920, 1032);
    bool handlingDpiChange = false;
    bool pendingRestoreSync = false;

    Bitmap exeIconBitmap;
    int exeIconPx;
    Icon ownedFormIcon;

    Font titleFont;
    Font subtitleFont;
    Font badgeFont;
    Font sectionHeadFont;
    Font bodyFont;
    Font bodyBoldFont;
    Font smallFont;
    Font smallBoldFont;
    Font buttonFont;
    Font monoFont;
    Font monoBoldFont;

    readonly string candidateFontFamily;
    readonly string sourceHanPreviewFamily;
    readonly string monoFontFamily;

    internal InstallerDialog(InstallerDialogOptions options)
    {
        this.options = options;
        this.allowPreferenceSelection = options.AllowPreferenceSelection;
        this.stepTitles = StepTitlesFor(options.Mode);
        this.wenKaiInstalled = UserPreferences.DetectInstalledFontFamily(Machine.FindDownloadableFont("lxgw-wenkai")) != null;
        string detectedSourceHan = UserPreferences.DetectInstalledFontFamily(Machine.FindDownloadableFont("source-han-sans"));
        this.sourceHanInstalled = detectedSourceHan != null;
        this.candidateFontFamily = ResolveAvailableFont("LXGW WenKai", "Microsoft YaHei UI");
        this.sourceHanPreviewFamily = ResolveAvailableFont(detectedSourceHan ?? "Source Han Sans SC", "Microsoft YaHei UI");
        this.monoFontFamily = ResolveAvailableFont("Cascadia Mono", "Consolas");

        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
        DoubleBuffered = true;
        AutoScaleMode = AutoScaleMode.None;
        FormBorderStyle = FormBorderStyle.FixedDialog;
        MaximizeBox = false;
        MinimizeBox = true;
        StartPosition = FormStartPosition.Manual;
        Text = TitleFor(options);
        BackColor = ColorPageBg;

        ownedFormIcon = Native.ExtractExeFormIcon();
        if (ownedFormIcon != null) Icon = ownedFormIcon;

        Native.DisplayMetrics initialDisplay = Native.QueryDisplayForCursor();
        windowDpi = initialDisplay.Dpi > 0 ? initialDisplay.Dpi : 96;
        if (initialDisplay.WorkArea.Width > 0 && initialDisplay.WorkArea.Height > 0) {
            activeWorkArea = initialDisplay.WorkArea;
        }
        CreateParams initCp = CreateParams;
        uiScale = ComputeEffectiveScaleForMetrics(windowDpi, activeWorkArea, MaxSessionClientHeight(), initCp.Style, initCp.ExStyle);

        InitializePreferenceDefaults(initialDisplay);
        RebuildFonts();
        InitializeControls();
        SetInitialContent();
        ApplyStageUi();

        Size initOuter = Native.OuterSizeForClientAndDpi(S(DesignClientWidth), S(TargetClientHeight()), initCp.Style, initCp.ExStyle, windowDpi);
        if (activeWorkArea.Width > 0 && activeWorkArea.Height > 0) {
            Location = new Point(
                activeWorkArea.Left + Math.Max(0, (activeWorkArea.Width - initOuter.Width) / 2),
                activeWorkArea.Top + Math.Max(0, (activeWorkArea.Height - initOuter.Height) / 2)
            );
        }

        FormClosing += delegate(object sender, FormClosingEventArgs e) {
            if (stage == InstallerStage.Running || restartingApps) e.Cancel = true;
        };
    }

    internal float UiScale { get { return uiScale; } }
    internal int WindowDpi { get { return windowDpi; } }
    internal Rectangle OrientBarBoundsForTest { get { return orientBar.Bounds; } }
    internal Rectangle SizeBarBoundsForTest { get { return sizeBar.Bounds; } }
    internal Rectangle FontBarBoundsForTest { get { return fontBar.Bounds; } }
    internal Rectangle ActionButtonBoundsForTest { get { return actionButton.Bounds; } }
    internal Rectangle CloseButtonBoundsForTest { get { return closeButton.Bounds; } }
    internal int ScaledForTest(int logicalPx) { return S(logicalPx); }

    internal static float ScaleForControl(Control control)
    {
        if (control != null) {
            var dialog = control.FindForm() as InstallerDialog;
            if (dialog != null && dialog.uiScale > 0f) return dialog.uiScale;
            if (control.IsHandleCreated) {
                int dpi = Native.QueryDisplayForWindow(control.Handle).Dpi;
                if (dpi > 0) return dpi / 96f;
            }
        }
        int curDpi = Native.QueryDisplayForCursor().Dpi;
        return curDpi > 0 ? curDpi / 96f : 1f;
    }

    internal static float ComputeEffectiveScaleForMetrics(
        int dpi,
        Rectangle workArea,
        int maxDesignClientHeight,
        int windowStyle,
        int windowExStyle)
    {
        int safeDpi = dpi > 0 ? dpi : 96;
        float rawScale = safeDpi / 96f;
        if (workArea.Width <= 0 || workArea.Height <= 0) return rawScale;

        Size sampleOuter = Native.OuterSizeForClientAndDpi(200, 200, windowStyle, windowExStyle, safeDpi);
        int nonClientW = Math.Max(0, sampleOuter.Width - 200);
        int nonClientH = Math.Max(0, sampleOuter.Height - 200);
        const int workMargin = 16;

        int availClientW = workArea.Width - nonClientW - workMargin;
        int availClientH = workArea.Height - nonClientH - workMargin;
        if (availClientW <= 240 || availClientH <= 220) return Math.Max(0.75f, rawScale);

        int designH = Math.Max(400, maxDesignClientHeight);
        float maxScaleW = (float)availClientW / (float)DesignClientWidth;
        float maxScaleH = (float)availClientH / (float)designH;
        float fitted = Math.Min(rawScale, Math.Min(maxScaleW, maxScaleH));
        return Math.Max(0.75f, fitted);
    }

    int MaxSessionClientHeight()
    {
        return allowPreferenceSelection ? 630 : 498;
    }

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        Native.ConfigureModernWindow(
            Handle,
            false,
            ColorTranslator.ToWin32(ColorPageBg),
            ColorTranslator.ToWin32(ColorTextSecondary)
        );
        SyncDisplayAndLayout(Native.QueryDisplayForWindow(Handle), null, true);
    }

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == WmDpiChanged) {
            HandleWmDpiChanged(m.WParam, m.LParam);
            m.Result = IntPtr.Zero;
            return;
        }
        base.WndProc(ref m);
        if (!IsHandleCreated || handlingDpiChange) return;

        if (m.Msg == WmDisplayChange) {
            if (Native.IsIconic(Handle)) {
                pendingRestoreSync = true;
                return;
            }
            handlingDpiChange = true;
            try {
                SyncDisplayAndLayout(Native.QueryDisplayForWindow(Handle), null, false);
            }
            finally {
                handlingDpiChange = false;
            }
        }
        else if (m.Msg == WmSize && ((int)(m.WParam.ToInt64() & 0xFFFF) == SizeRestored) && pendingRestoreSync && !Native.IsIconic(Handle)) {
            pendingRestoreSync = false;
            handlingDpiChange = true;
            try {
                SyncDisplayAndLayout(Native.QueryDisplayForWindow(Handle), null, false);
            }
            finally {
                handlingDpiChange = false;
            }
        }
    }

    void HandleWmDpiChanged(IntPtr wParam, IntPtr lParam)
    {
        if (handlingDpiChange || !IsHandleCreated) return;
        long wp = wParam.ToInt64();
        int newDpi = (int)((wp >> 16) & 0xFFFF);
        if (newDpi <= 0) newDpi = (int)(wp & 0xFFFF);
        if (newDpi <= 0) newDpi = Native.QueryDisplayForWindow(Handle).Dpi;

        if (Native.IsIconic(Handle)) {
            if (newDpi > 0) windowDpi = newDpi;
            pendingRestoreSync = true;
            return;
        }

        handlingDpiChange = true;
        try {
            Native.NativeRect? suggested = null;
            Native.DisplayMetrics display;
            if (lParam != IntPtr.Zero) {
                var rect = (Native.NativeRect)Marshal.PtrToStructure(lParam, typeof(Native.NativeRect));
                suggested = rect;
                display = Native.QueryDisplayForRect(rect, newDpi);
            }
            else {
                display = Native.QueryDisplayForWindow(Handle);
                display.Dpi = newDpi;
            }

            SyncDisplayAndLayout(display, suggested, false);
        }
        finally {
            handlingDpiChange = false;
        }
    }

    void SyncDisplayAndLayout(Native.DisplayMetrics display, Native.NativeRect? suggestedOuter, bool recenterInWorkArea)
    {
        int nextDpi = display.Dpi > 0 ? display.Dpi : 96;
        Rectangle nextWork = display.WorkArea.Width > 0 && display.WorkArea.Height > 0
            ? display.WorkArea
            : activeWorkArea;
        CreateParams cp = CreateParams;
        float nextScale = ComputeEffectiveScaleForMetrics(nextDpi, nextWork, MaxSessionClientHeight(), cp.Style, cp.ExStyle);
        bool scaleChanged = Math.Abs(nextScale - uiScale) > 0.001f;

        windowDpi = nextDpi;
        activeWorkArea = nextWork;
        if (scaleChanged) {
            uiScale = nextScale;
            RebuildFonts();
            RefreshPreferenceControls();
        }

        LayoutElementsWithPlacement(suggestedOuter, recenterInWorkArea);
        Invalidate(true);
    }

    protected override void Dispose(bool disposing)
    {
        base.Dispose(disposing);
        if (disposing) {
            DisposeFonts();
            if (exeIconBitmap != null) {
                exeIconBitmap.Dispose();
                exeIconBitmap = null;
            }
            if (ownedFormIcon != null) {
                ownedFormIcon.Dispose();
                ownedFormIcon = null;
            }
        }
    }

    internal static void ConfigureCrispGraphics(Graphics g)
    {
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.PixelOffsetMode = PixelOffsetMode.Half;
        g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
    }

    internal static Color BlendColor(Color a, Color b, float weightB)
    {
        int r = (int)Math.Round(a.R * (1f - weightB) + b.R * weightB);
        int g = (int)Math.Round(a.G * (1f - weightB) + b.G * weightB);
        int bl = (int)Math.Round(a.B * (1f - weightB) + b.B * weightB);
        return Color.FromArgb(Math.Max(0, Math.Min(255, r)), Math.Max(0, Math.Min(255, g)), Math.Max(0, Math.Min(255, bl)));
    }

    internal static GraphicsPath RoundedRectF(float x, float y, float w, float h, float radius)
    {
        float r = Math.Max(0.5f, Math.Min(radius, Math.Min(w, h) * 0.5f));
        float d = r * 2f;
        var path = new GraphicsPath();
        path.AddArc(x, y, d, d, 180f, 90f);
        path.AddArc(x + w - d, y, d, d, 270f, 90f);
        path.AddArc(x + w - d, y + h - d, d, d, 0f, 90f);
        path.AddArc(x, y + h - d, d, d, 90f, 90f);
        path.CloseFigure();
        return path;
    }

    internal void ApplySnapshotStateForTest(
        InstallerStage testStage,
        int step,
        int percent,
        string summary,
        string detail,
        string note,
        string launchExe,
        string logPath,
        int orientation,
        InstallerSizePreset preset)
    {
        stage = testStage;
        activeStep = step;
        progressPercent = percent;
        selectedOrientation = orientation == 1 ? 1 : 0;
        selectedPreset = preset;
        lastLogPath = logPath;
        launchExePath = launchExe;
        noteText = note;

        if (testStage == InstallerStage.Ready) {
            SetInitialContent();
        }
        else if (testStage == InstallerStage.Running) {
            badgeText = null;
            headlineText = summary ?? RunningHeadline(options.Mode);
            statusMessage = detail ?? "正在写入 Program Files、注册所选候选字体与系统 TSF 文本服务…";
        }
        else if (testStage == InstallerStage.Succeeded) {
            badgeText = rebootScheduled ? "待重启清理" : "已就绪";
            headlineText = summary ?? SucceededHeadline(options.Mode);
            statusMessage = detail ?? SucceededDetail(options.Mode);
        }
        else {
            badgeText = "未完成";
            headlineText = summary ?? (options.Mode == InstallerMode.Uninstall ? "卸载未完成" : "安装未完成");
            statusMessage = detail ?? "安装未能完成，请查看日志了解具体原因。";
            copyPayload = statusMessage;
        }
        ApplyStageUi();
    }

    int S(int logicalPx)
    {
        return (int)Math.Round(logicalPx * uiScale);
    }

    static string ResolveAvailableFont(string preferred, string fallback)
    {
        try {
            using (var col = new InstalledFontCollection()) {
                foreach (FontFamily fam in col.Families) {
                    if (String.Equals(fam.Name, preferred, StringComparison.OrdinalIgnoreCase)) return fam.Name;
                }
            }
        }
        catch (Exception) { }
        return fallback;
    }

    void DisposeFonts()
    {
        if (titleFont != null) { titleFont.Dispose(); titleFont = null; }
        if (subtitleFont != null) { subtitleFont.Dispose(); subtitleFont = null; }
        if (badgeFont != null) { badgeFont.Dispose(); badgeFont = null; }
        if (sectionHeadFont != null) { sectionHeadFont.Dispose(); sectionHeadFont = null; }
        if (bodyFont != null) { bodyFont.Dispose(); bodyFont = null; }
        if (bodyBoldFont != null) { bodyBoldFont.Dispose(); bodyBoldFont = null; }
        if (smallFont != null) { smallFont.Dispose(); smallFont = null; }
        if (smallBoldFont != null) { smallBoldFont.Dispose(); smallBoldFont = null; }
        if (buttonFont != null) { buttonFont.Dispose(); buttonFont = null; }
        if (monoFont != null) { monoFont.Dispose(); monoFont = null; }
        if (monoBoldFont != null) { monoBoldFont.Dispose(); monoBoldFont = null; }
    }

    void RebuildFonts()
    {
        Font[] oldFonts = new Font[] {
            titleFont, subtitleFont, badgeFont, sectionHeadFont,
            bodyFont, bodyBoldFont, smallFont, smallBoldFont,
            buttonFont, monoFont, monoBoldFont
        };

        titleFont = new Font("Microsoft YaHei UI", 21f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        subtitleFont = new Font("Microsoft YaHei UI", 13f * uiScale, FontStyle.Regular, GraphicsUnit.Pixel);
        badgeFont = new Font("Microsoft YaHei UI", 12f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        sectionHeadFont = new Font("Microsoft YaHei UI", 17f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        bodyFont = new Font("Microsoft YaHei UI", 14f * uiScale, FontStyle.Regular, GraphicsUnit.Pixel);
        bodyBoldFont = new Font("Microsoft YaHei UI", 14f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        smallFont = new Font("Microsoft YaHei UI", 13f * uiScale, FontStyle.Regular, GraphicsUnit.Pixel);
        smallBoldFont = new Font("Microsoft YaHei UI", 13f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        buttonFont = new Font("Microsoft YaHei UI", 14f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);
        monoFont = new Font(monoFontFamily, 12f * uiScale, FontStyle.Regular, GraphicsUnit.Pixel);
        monoBoldFont = new Font(monoFontFamily, 13f * uiScale, FontStyle.Bold, GraphicsUnit.Pixel);

        actionButton.Font = buttonFont;
        closeButton.Font = buttonFont;
        secondaryAction.Font = smallBoldFont;
        orientBar.SetFonts(smallFont, smallBoldFont, smallFont);
        sizeBar.SetFonts(smallFont, smallBoldFont, smallFont);
        fontBar.SetFonts(smallFont, smallBoldFont, smallFont);
        logLink.Font = smallFont;
        copyLink.Font = smallFont;
        restartAppsLink.Font = smallFont;

        foreach (Font old in oldFonts) {
            if (old != null) old.Dispose();
        }
    }

    bool ShowPreferencesUi()
    {
        return allowPreferenceSelection && stage == InstallerStage.Ready;
    }

    void InitializePreferenceDefaults(Native.DisplayMetrics display)
    {
        if (!allowPreferenceSelection) return;
        Rectangle screen = display.MonitorBounds.Width > 0 && display.MonitorBounds.Height > 0
            ? display.MonitorBounds
            : (Screen.PrimaryScreen != null ? Screen.PrimaryScreen.Bounds : new Rectangle(0, 0, 1920, 1080));
        float nativeMonitorScale = display.Dpi > 0 ? display.Dpi / 96f : uiScale;
        int logicalH = (int)Math.Round(screen.Height / Math.Max(1f, nativeMonitorScale));
        if (logicalH <= 900) recommendedPreset = InstallerSizePreset.Compact;
        else if (logicalH >= 1320) recommendedPreset = InstallerSizePreset.Large;
        else recommendedPreset = InstallerSizePreset.Standard;

        if (options.ExistingAppearance != null && options.ExistingAppearance.Exists) {
            hasKeepExistingOption = true;
            selectedOrientation = options.ExistingAppearance.Orientation == 1 ? 1 : 0;
            selectedPreset = InstallerSizePreset.KeepExisting;
            selectedFontChoice = InstallerFontChoice.KeepExisting;
        }
        else {
            hasKeepExistingOption = false;
            selectedOrientation = 0;
            selectedPreset = recommendedPreset;
            selectedFontChoice = InstallerFontChoice.LxgwWenKai;
        }
    }

    void InitializeControls()
    {
        actionButton.Click += delegate { RunOperation(); };
        closeButton.Click += delegate { Close(); };
        secondaryAction.Click += delegate { LaunchSettings(); };
        secondaryAction.Visible = false;

        orientBar.SelectedIndexChanged += delegate {
            selectedOrientation = orientBar.SelectedIndex == 1 ? 1 : 0;
            Invalidate();
        };
        sizeBar.SelectedIndexChanged += delegate {
            selectedPreset = PresetFromBarIndex(sizeBar.SelectedIndex);
            Invalidate();
        };
        fontBar.SelectedIndexChanged += delegate {
            selectedFontChoice = FontChoiceFromBarIndex(fontBar.SelectedIndex);
            Invalidate();
        };

        logLink.Text = "查看安装日志";
        logLink.Visible = false;
        logLink.Click += delegate { OpenLogFile(); };

        copyLink.Text = "复制详情";
        copyLink.Visible = false;
        copyLink.Click += delegate { CopyDiagnosticText(); };

        restartAppsLink.Text = "优雅重启上述应用";
        restartAppsLink.Visible = false;
        restartAppsLink.Click += delegate { RestartStaleUserApps(); };

        Controls.AddRange(new Control[] {
            actionButton, closeButton, secondaryAction,
            orientBar, sizeBar, fontBar,
            logLink, copyLink, restartAppsLink
        });
    }

    InstallerSizePreset PresetFromBarIndex(int index)
    {
        if (hasKeepExistingOption) {
            if (index == 0) return InstallerSizePreset.KeepExisting;
            if (index == 1) return InstallerSizePreset.Compact;
            if (index == 2) return InstallerSizePreset.Standard;
            return InstallerSizePreset.Large;
        }
        if (index == 0) return InstallerSizePreset.Compact;
        if (index == 1) return InstallerSizePreset.Standard;
        return InstallerSizePreset.Large;
    }

    int BarIndexFromPreset(InstallerSizePreset preset)
    {
        if (hasKeepExistingOption) {
            if (preset == InstallerSizePreset.KeepExisting) return 0;
            if (preset == InstallerSizePreset.Compact) return 1;
            if (preset == InstallerSizePreset.Standard) return 2;
            return 3;
        }
        if (preset == InstallerSizePreset.Compact) return 0;
        if (preset == InstallerSizePreset.Standard) return 1;
        return 2;
    }

    InstallerFontChoice FontChoiceFromBarIndex(int index)
    {
        if (hasKeepExistingOption) {
            if (index == 0) return InstallerFontChoice.KeepExisting;
            if (index == 1) return InstallerFontChoice.LxgwWenKai;
            if (index == 2) return InstallerFontChoice.SourceHanSans;
            return InstallerFontChoice.SystemYaHei;
        }
        if (index == 0) return InstallerFontChoice.LxgwWenKai;
        if (index == 1) return InstallerFontChoice.SourceHanSans;
        return InstallerFontChoice.SystemYaHei;
    }

    int BarIndexFromFontChoice(InstallerFontChoice fontChoice)
    {
        if (hasKeepExistingOption) {
            if (fontChoice == InstallerFontChoice.KeepExisting) return 0;
            if (fontChoice == InstallerFontChoice.LxgwWenKai) return 1;
            if (fontChoice == InstallerFontChoice.SourceHanSans) return 2;
            return 3;
        }
        if (fontChoice == InstallerFontChoice.LxgwWenKai || fontChoice == InstallerFontChoice.KeepExisting) return 0;
        if (fontChoice == InstallerFontChoice.SourceHanSans) return 1;
        return 2;
    }

    void RefreshPreferenceControls()
    {
        bool show = ShowPreferencesUi();
        orientBar.Visible = show;
        sizeBar.Visible = show;
        fontBar.Visible = show;
        if (!show) return;

        orientBar.SetItems(new SegmentedItem[] {
            new SegmentedItem("竖版列表", "上下选词", false),
            new SegmentedItem("横版单行", "左右选词", false)
        }, selectedOrientation == 1 ? 1 : 0);

        if (hasKeepExistingOption) {
            sizeBar.SetItems(new SegmentedItem[] {
                new SegmentedItem("保持现有", null, false),
                new SegmentedItem("紧凑 85%", null, false),
                new SegmentedItem("标准 100%", null, false),
                new SegmentedItem("舒展 110%", null, false)
            }, BarIndexFromPreset(selectedPreset));

            fontBar.SetItems(new SegmentedItem[] {
                new SegmentedItem("保持现有", null, false),
                new SegmentedItem("霞鹜文楷", wenKaiInstalled ? "已装" : "下载", false),
                new SegmentedItem("思源黑体", sourceHanInstalled ? "已装" : "下载", false),
                new SegmentedItem("系统雅黑", null, false)
            }, BarIndexFromFontChoice(selectedFontChoice));
        }
        else {
            sizeBar.SetItems(new SegmentedItem[] {
                new SegmentedItem("紧凑 85%", recommendedPreset == InstallerSizePreset.Compact ? "推荐" : null, recommendedPreset == InstallerSizePreset.Compact),
                new SegmentedItem("标准 100%", recommendedPreset == InstallerSizePreset.Standard ? "推荐" : null, recommendedPreset == InstallerSizePreset.Standard),
                new SegmentedItem("舒展 110%", recommendedPreset == InstallerSizePreset.Large ? "推荐" : null, recommendedPreset == InstallerSizePreset.Large)
            }, BarIndexFromPreset(selectedPreset));

            fontBar.SetItems(new SegmentedItem[] {
                new SegmentedItem("霞鹜文楷", wenKaiInstalled ? "推荐 · 已装" : "推荐", true),
                new SegmentedItem("思源黑体", sourceHanInstalled ? "已安装" : "自动下载", false),
                new SegmentedItem("系统雅黑", "免下载", false)
            }, BarIndexFromFontChoice(selectedFontChoice));
        }
    }

    int TargetClientHeight()
    {
        if (ShowPreferencesUi()) return 630;
        if (stage == InstallerStage.Ready) return 404; // Uninstall ready
        if (stage == InstallerStage.Running) return 480;
        if (stage == InstallerStage.Succeeded) return String.IsNullOrEmpty(noteText) ? 446 : 498;
        return 456; // Failed
    }

    int MeasureLinkWidth(string text, int minWidth)
    {
        if (String.IsNullOrEmpty(text) || smallFont == null) return minWidth;
        Size sz = TextRenderer.MeasureText(text, smallFont, new Size(S(240), S(24)), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
        return Math.Max(minWidth, sz.Width + S(6));
    }

    void LayoutElements()
    {
        LayoutElementsWithPlacement(null, false);
    }

    void LayoutElementsWithPlacement(Native.NativeRect? suggestedOuter, bool recenterInWorkArea)
    {
        int targetW = S(DesignClientWidth);
        int targetH = S(TargetClientHeight());
        if (IsHandleCreated) {
            CreateParams cp = CreateParams;
            Native.ResizeWindowForClientDpi(
                Handle,
                targetW,
                targetH,
                cp.Style,
                cp.ExStyle,
                windowDpi,
                suggestedOuter,
                activeWorkArea,
                recenterInWorkArea
            );
        }
        else {
            ClientSize = new Size(targetW, targetH);
        }

        int clientW = ClientSize.Width > 0 ? ClientSize.Width : targetW;
        int clientH = ClientSize.Height > 0 ? ClientSize.Height : targetH;
        int margin = S(40);

        if (ShowPreferencesUi()) {
            int barLeft = S(132);
            int barW = Math.Max(S(240), clientW - barLeft - margin);
            int barH = S(44);
            orientBar.SetBounds(barLeft, S(124), barW, barH);
            sizeBar.SetBounds(barLeft, S(186), barW, barH);
            fontBar.SetBounds(barLeft, S(248), barW, barH);
        }

        int footerTop = clientH - S(78);
        int btnY = footerTop + S(19);
        int btnH = S(40);
        int rightEdge = clientW - margin;
        int gap = S(12);

        if (showPrimaryAction) {
            int actionW = S(124);
            int closeW = S(96);
            actionButton.SetBounds(rightEdge - actionW, btnY, actionW, btnH);
            closeButton.SetBounds(actionButton.Left - gap - closeW, btnY, closeW, btnH);
        }
        else {
            int closeW = stage == InstallerStage.Succeeded ? S(112) : S(96);
            closeButton.SetBounds(rightEdge - closeW, btnY, closeW, btnH);
        }

        secondaryAction.SetBounds(margin, btnY + S(1), S(148), S(38));

        int linkLeft = showSecondaryAction ? secondaryAction.Right + S(16) : margin;
        int linkY = btnY + S(10);
        int linkH = S(20);
        logLink.Text = options.Mode == InstallerMode.Uninstall ? "查看卸载日志" : "查看安装日志";
        logLink.SetBounds(linkLeft, linkY, MeasureLinkWidth(logLink.Text, S(86)), linkH);
        copyLink.SetBounds(logLink.Right + S(14), linkY, MeasureLinkWidth(copyLink.Text, S(64)), linkH);
        int restartLeft = logLink.Visible ? logLink.Right + S(14) : linkLeft;
        restartAppsLink.SetBounds(restartLeft, linkY, MeasureLinkWidth(restartAppsLink.Text, S(116)), linkH);
    }

    void SetInitialContent()
    {
        switch (options.Mode) {
            case InstallerMode.Upgrade:
                badgeText = "覆盖更新";
                headlineText = "发现已安装的旧版本，可直接升级";
                statusMessage = null;
                break;
            case InstallerMode.Repair:
                badgeText = "完整性修复";
                headlineText = "当前版本已安装，可进行完整性修复";
                statusMessage = null;
                break;
            case InstallerMode.Uninstall:
                badgeText = "安全卸载";
                headlineText = "移除系统程序与输入法注册";
                statusMessage = "卸载将立即停止后台输入引擎，并从当前用户的 Windows 语言列表中移出本输入法。";
                break;
            default:
                badgeText = null;
                headlineText = "Windows 11 x64 输入法安装";
                statusMessage = null;
                break;
        }
    }

    void ApplyStageUi()
    {
        StyleSecondaryButton(secondaryAction);

        if (stage == InstallerStage.Ready) {
            showPrimaryAction = true;
            showSecondaryAction = false;
            actionButton.Visible = true;
            actionButton.Enabled = true;
            actionButton.Text = ReadyActionLabel(options.Mode);
            if (options.Mode == InstallerMode.Uninstall) StyleDangerButton(actionButton);
            else StylePrimaryButton(actionButton);

            closeButton.Visible = true;
            closeButton.Enabled = true;
            closeButton.Text = "取消";
            StyleSecondaryButton(closeButton);

            secondaryAction.Visible = false;
            logLink.Visible = false;
            copyLink.Visible = false;
            restartAppsLink.Visible = false;
            AcceptButton = actionButton;
            CancelButton = closeButton;
        }
        else if (stage == InstallerStage.Running) {
            showPrimaryAction = false;
            showSecondaryAction = false;
            actionButton.Visible = false;
            actionButton.Enabled = false;

            closeButton.Visible = true;
            closeButton.Enabled = false;
            closeButton.Text = "取消";
            StyleSecondaryButton(closeButton);

            secondaryAction.Visible = false;
            logLink.Visible = false;
            copyLink.Visible = false;
            restartAppsLink.Visible = false;
            AcceptButton = null;
            CancelButton = null;
        }
        else if (stage == InstallerStage.Succeeded) {
            showPrimaryAction = false;
            showSecondaryAction = options.Mode != InstallerMode.Uninstall && !String.IsNullOrEmpty(launchExePath) && File.Exists(launchExePath);
            actionButton.Visible = false;
            actionButton.Enabled = false;

            closeButton.Visible = true;
            closeButton.Enabled = !restartingApps;
            closeButton.Text = "完成";
            StylePrimaryButton(closeButton);

            secondaryAction.Visible = showSecondaryAction;
            secondaryAction.Enabled = !restartingApps;
            secondaryAction.Text = "打开输入法设置";
            logLink.Visible = !String.IsNullOrEmpty(lastLogPath) && File.Exists(lastLogPath);
            copyLink.Visible = false;
            restartAppsLink.Visible = options.Mode != InstallerMode.Uninstall && staleUserApps.Count > 0 && (staleDllPaths.Count > 0 || staleUserPids.Count > 0);
            restartAppsLink.Enabled = !restartingApps;
            AcceptButton = closeButton;
            CancelButton = closeButton;
        }
        else {
            showPrimaryAction = true;
            showSecondaryAction = false;
            actionButton.Visible = true;
            actionButton.Enabled = true;
            actionButton.Text = "重试";
            if (options.Mode == InstallerMode.Uninstall) StyleDangerButton(actionButton);
            else StylePrimaryButton(actionButton);

            closeButton.Visible = true;
            closeButton.Enabled = true;
            closeButton.Text = "关闭";
            StyleSecondaryButton(closeButton);

            secondaryAction.Visible = false;
            logLink.Visible = !String.IsNullOrEmpty(lastLogPath) && File.Exists(lastLogPath);
            copyLink.Visible = !String.IsNullOrEmpty(copyPayload);
            restartAppsLink.Visible = false;
            AcceptButton = null;
            CancelButton = closeButton;
        }

        RefreshPreferenceControls();
        LayoutElements();
        Invalidate(true);
    }

    void StylePrimaryButton(PillButton button)
    {
        button.FillColor = ColorAccentPrimary;
        button.HoverColor = ColorAccentHover;
        button.PressedColor = ColorAccentPressed;
        button.StrokeColor = Color.FromArgb(0x8C, 0x29, 0x0E);
        button.LabelColor = Color.White;
        button.ShowStroke = false;
    }

    void StyleDangerButton(PillButton button)
    {
        button.FillColor = ColorDangerPrimary;
        button.HoverColor = ColorDangerHover;
        button.PressedColor = ColorDangerPressed;
        button.StrokeColor = Color.FromArgb(0x8E, 0x22, 0x16);
        button.LabelColor = Color.White;
        button.ShowStroke = false;
    }

    void StyleSecondaryButton(PillButton button)
    {
        button.FillColor = ColorTrackBg;
        button.HoverColor = ColorTrackHover;
        button.PressedColor = ColorTrackPressed;
        button.StrokeColor = ColorBorderSubtle;
        button.LabelColor = ColorTextPrimary;
        button.ShowStroke = true;
    }

    void RunOperation()
    {
        if (stage == InstallerStage.Running || options.Execute == null) return;
        stage = InstallerStage.Running;
        rebootScheduled = false;
        activeStep = 0;
        progressPercent = 18;
        badgeText = null;
        noteText = null;
        copyPayload = null;
        copyLink.Text = "复制详情";
        lastLogPath = null;
        launchExePath = null;
        staleUserApps.Clear();
        staleDllPaths.Clear();
        staleUserPids.Clear();
        headlineText = RunningHeadline(options.Mode);
        statusMessage = options.Mode == InstallerMode.Uninstall ? "正在准备安全清理…" : "正在准备安装环境…";
        ApplyStageUi();

        var choice = new InstallerUserChoice {
            Orientation = selectedOrientation,
            SizePreset = selectedPreset,
            FontChoice = selectedFontChoice,
            OnFontDownloadFailure = delegate(string fontName, string reason) {
                return PromptFontDownloadFailure(fontName, reason);
            }
        };
        var worker = new BackgroundWorker();
        worker.WorkerReportsProgress = true;
        worker.ProgressChanged += delegate(object sender, ProgressChangedEventArgs e) {
            string msg = e.UserState as string;
            if (!String.IsNullOrEmpty(msg)) {
                statusMessage = msg;
                AdvanceProgressFromMessage(msg);
                Invalidate();
            }
        };
        worker.DoWork += delegate(object sender, DoWorkEventArgs e) {
            e.Result = options.Execute(choice, delegate(string msg) { worker.ReportProgress(0, msg); });
        };
        worker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e) {
            try {
                if (e.Error == null) {
                    var res = e.Result as InstallerUiResult;
                    if (res != null && res.Success) {
                        stage = InstallerStage.Succeeded;
                        rebootScheduled = res.RebootScheduled;
                        activeStep = stepTitles.Length;
                        progressPercent = 100;
                        lastLogPath = res.LogPath;
                        launchExePath = res.LaunchExecutable;
                        staleUserApps.AddRange(res.StaleUserApps);
                        staleDllPaths.AddRange(res.StaleDllPaths);
                        staleUserPids.AddRange(res.StaleUserPids);
                        badgeText = res.RebootScheduled ? "待重启清理" : "已就绪";
                        headlineText = res.Summary ?? SucceededHeadline(options.Mode);
                        statusMessage = res.Detail ?? SucceededDetail(options.Mode);
                        if (res.Notes.Count > 0) noteText = String.Join("  ", res.Notes.ToArray());
                        ApplyStageUi();
                        return;
                    }
                    stage = InstallerStage.Failed;
                    lastLogPath = res == null ? null : res.LogPath;
                    badgeText = "未完成";
                    headlineText = "操作未完成";
                    statusMessage = res != null && !String.IsNullOrEmpty(res.Summary) ? res.Summary : "请查看日志了解详情。";
                    noteText = res != null && !String.IsNullOrEmpty(res.Detail) ? res.Detail : null;
                    copyPayload = (statusMessage ?? "") + Environment.NewLine + (noteText ?? "") + Environment.NewLine + "Log: " + (lastLogPath ?? "");
                    ApplyStageUi();
                    return;
                }

                stage = InstallerStage.Failed;
                badgeText = "未完成";
                headlineText = options.Mode == InstallerMode.Uninstall ? "卸载未完成" : "安装未完成";
                string rawError = e.Error.Message ?? "未知错误";
                statusMessage = FirstLine(rawError);
                noteText = RestLines(rawError);
                if (String.IsNullOrEmpty(noteText) && e.Error.InnerException != null) noteText = e.Error.InnerException.Message;
                lastLogPath = TryInferLatestLog(options.Mode);
                copyPayload = rawError + (String.IsNullOrEmpty(lastLogPath) ? "" : Environment.NewLine + "Log: " + lastLogPath);
                ApplyStageUi();
            }
            finally {
                worker.Dispose();
            }
        };
        worker.RunWorkerAsync();
    }

    InstallerFontFailureAction PromptFontDownloadFailure(string fontName, string reason)
    {
        if (InvokeRequired) {
            return (InstallerFontFailureAction)Invoke(
                new Func<string, string, InstallerFontFailureAction>(PromptFontDownloadFailure),
                fontName,
                reason
            );
        }
        DialogResult res = MessageBox.Show(
            this,
            "未能下载" + fontName + "字体：\n" + reason + "\n\n• 是：重试下载\n• 否：暂用系统自带「微软雅黑」继续安装\n• 取消：中止安装",
            "字体下载失败",
            MessageBoxButtons.YesNoCancel,
            MessageBoxIcon.Warning
        );
        if (res == DialogResult.Yes) return InstallerFontFailureAction.Retry;
        if (res == DialogResult.No) return InstallerFontFailureAction.FallbackSystemYaHei;
        return InstallerFontFailureAction.Cancel;
    }

    void AdvanceProgressFromMessage(string msg)
    {
        if (options.Mode == InstallerMode.Uninstall) {
            if (msg.Contains("移除系统注册") || msg.Contains("注销")) {
                activeStep = Math.Max(activeStep, 1);
                progressPercent = Math.Max(progressPercent, 62);
            }
            else if (msg.Contains("清理") || msg.Contains("快捷方式")) {
                activeStep = Math.Max(activeStep, 2);
                progressPercent = Math.Max(progressPercent, 88);
            }
            else {
                progressPercent = Math.Max(progressPercent, 28);
            }
            return;
        }

        if (msg.Contains("管理员") || msg.Contains("安装程序文件") || msg.Contains("覆盖更新")) {
            activeStep = Math.Max(activeStep, 1);
            progressPercent = Math.Max(progressPercent, 56);
        }
        else if (msg.Contains("应用界面") || msg.Contains("启用") || msg.Contains("启动") || msg.Contains("检查仍在使用")) {
            activeStep = Math.Max(activeStep, 2);
            progressPercent = Math.Max(progressPercent, 84);
        }
        else if (msg.Contains("正在下载") || msg.Contains("字体签名")) {
            progressPercent = Math.Max(progressPercent, 36);
        }
        else {
            progressPercent = Math.Max(progressPercent, 26);
        }
    }

    void LaunchSettings()
    {
        if (String.IsNullOrEmpty(launchExePath) || !File.Exists(launchExePath)) return;
        try {
            var info = new ProcessStartInfo(launchExePath);
            info.WorkingDirectory = Path.GetDirectoryName(launchExePath);
            info.UseShellExecute = true;
            Process.Start(info);
        }
        catch (Exception) { }
    }

    void OpenLogFile()
    {
        if (String.IsNullOrEmpty(lastLogPath) || !File.Exists(lastLogPath)) return;
        try {
            Process.Start(new ProcessStartInfo(lastLogPath) { UseShellExecute = true });
        }
        catch (Exception) { }
    }

    void CopyDiagnosticText()
    {
        if (String.IsNullOrEmpty(copyPayload)) return;
        try {
            Clipboard.SetText(copyPayload);
            copyLink.Text = "已复制";
        }
        catch (Exception) { }
    }

    void RestartStaleUserApps()
    {
        if (restartingApps || staleUserApps.Count == 0 || (staleDllPaths.Count == 0 && staleUserPids.Count == 0)) return;
        string preview = String.Join("、", staleUserApps.GetRange(0, Math.Min(6, staleUserApps.Count)).ToArray()) + (staleUserApps.Count > 6 ? " 等" : "");
        DialogResult confirm = MessageBox.Show(
            this,
            "将通过 Windows Restart Manager 尝试优雅关闭并重新打开以下应用：\n" + preview + "\n\n（不会关闭或重启 Windows 资源管理器；如有未保存文档，应用会先提示保存）",
            "优雅重启应用",
            MessageBoxButtons.OKCancel,
            MessageBoxIcon.Information
        );
        if (confirm != DialogResult.OK) return;

        restartingApps = true;
        noteText = "正在通过 Windows Restart Manager 优雅关闭并恢复应用（如有未保存文档请按提示保存）…";
        ApplyStageUi();

        var pathsCopy = new List<string>(staleDllPaths);
        var pidsCopy = new List<int>(staleUserPids);
        var worker = new BackgroundWorker();
        worker.DoWork += delegate(object sender, DoWorkEventArgs e) {
            string message;
            JObject summary = AppRestarter.RestartUserAppsHoldingFiles(pathsCopy, pidsCopy, out message);
            e.Result = new KeyValuePair<JObject, string>(summary, message);
        };
        worker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e) {
            try {
                restartingApps = false;
                if (e.Error != null) {
                    ApplyStageUi();
                    MessageBox.Show(this, "重启应用时出现错误：" + e.Error.Message, "优雅重启应用", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                var outcome = (KeyValuePair<JObject, string>)e.Result;
                noteText = outcome.Value;
                bool restarted = false;
                if (outcome.Key != null) {
                    foreach (KeyValuePair<string, object> field in outcome.Key.Fields) {
                        if (field.Key == "restarted" && field.Value is bool) restarted = (bool)field.Value;
                    }
                }
                if (restarted) {
                    staleUserApps.Clear();
                    staleDllPaths.Clear();
                    staleUserPids.Clear();
                }
                ApplyStageUi();
            }
            finally {
                worker.Dispose();
            }
        };
        worker.RunWorkerAsync();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        Graphics g = e.Graphics;
        ConfigureCrispGraphics(g);

        int w = ClientSize.Width;
        int h = ClientSize.Height;
        int margin = S(40);
        int contentW = w - margin * 2;
        int headerH = S(96);
        int footerTop = h - S(78);

        using (var bgBrush = new SolidBrush(ColorPageBg)) {
            g.FillRectangle(bgBrush, 0, 0, w, h);
        }

        using (var divider = new Pen(ColorBorderSubtle, 1f)) {
            g.DrawLine(divider, 0, headerH, w, headerH);
            g.DrawLine(divider, 0, footerTop, w, footerTop);
        }

        PaintBrandIcon(g, margin, S(22), S(48));

        int titleLeft = S(108);
        int titleTop = S(20);
        string productTitle = options.ProductName ?? "";
        Size titleSize = TextRenderer.MeasureText(g, productTitle, titleFont, new Size(S(420), S(34)), TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine);
        int maxTitleW = String.IsNullOrEmpty(badgeText) ? w - titleLeft - margin : S(380);
        Rectangle titleRect = new Rectangle(titleLeft, titleTop, Math.Min(maxTitleW, titleSize.Width + S(4)), S(30));
        TextRenderer.DrawText(g, productTitle, titleFont, titleRect, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine);

        if (!String.IsNullOrEmpty(badgeText)) {
            PaintHeaderBadge(g, titleRect.Right + S(10), titleTop + S(3), badgeText);
        }

        Rectangle subRect = new Rectangle(titleLeft, S(53), w - titleLeft - margin, S(22));
        TextRenderer.DrawText(g, HeaderSubtitleText(), subtitleFont, subRect, ColorTextSecondary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        PaintFooterLeftMetadata(g, margin, footerTop);

        if (ShowPreferencesUi()) {
            Rectangle orientLbl = new Rectangle(margin, S(124), S(86), S(44));
            TextRenderer.DrawText(g, "候选排列", bodyFont, orientLbl, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);

            Rectangle sizeLbl = new Rectangle(margin, S(186), S(86), S(44));
            TextRenderer.DrawText(g, "界面尺寸", bodyFont, sizeLbl, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);

            Rectangle fontLbl = new Rectangle(margin, S(248), S(86), S(44));
            TextRenderer.DrawText(g, "候选字体", bodyFont, fontLbl, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);

            int stageTop = S(318);
            int stageH = Math.Min(S(204), Math.Max(S(110), footerTop - S(16) - stageTop));
            PaintCandidatePreviewStage(g, new Rectangle(margin, stageTop, contentW, stageH));
            return;
        }

        if (stage == InstallerStage.Ready) {
            PaintUninstallReadyBody(g, margin, headerH, contentW);
            return;
        }

        if (stage == InstallerStage.Running) {
            PaintRunningBody(g, margin, headerH, contentW);
            return;
        }

        if (stage == InstallerStage.Succeeded) {
            PaintSucceededBody(g, margin, headerH, contentW);
            return;
        }

        PaintFailedBody(g, margin, headerH, contentW);
    }

    void PaintBrandIcon(Graphics g, int x, int y, int size)
    {
        if (exeIconBitmap == null || exeIconPx != size) {
            if (exeIconBitmap != null) {
                exeIconBitmap.Dispose();
                exeIconBitmap = null;
            }
            exeIconBitmap = Native.ExtractExeIconBitmap(size);
            exeIconPx = size;
        }

        if (exeIconBitmap != null) {
            InterpolationMode prevInterp = g.InterpolationMode;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.DrawImage(exeIconBitmap, new Rectangle(x, y, size, size));
            g.InterpolationMode = prevInterp;
            return;
        }

        // Geometric Vermilion Panda fallback matching ADR-014 when running un-iconed test builds.
        float s = size / 48f;
        using (GraphicsPath sq = RoundedRectF(x, y, size, size, 11f * s))
        using (var bg = new SolidBrush(Color.FromArgb(0xDF, 0x59, 0x2E))) {
            g.FillPath(bg, sq);
            GraphicsState clipState = g.Save();
            g.SetClip(sq);

            using (var darkBrush = new SolidBrush(Color.FromArgb(0x1F, 0x1F, 0x1D)))
            using (var faceBrush = new SolidBrush(Color.FromArgb(0xF7, 0xEF, 0xE1))) {
                g.FillEllipse(darkBrush, x + 3.5f * s, y + 4.5f * s, 15f * s, 15f * s);
                g.FillEllipse(darkBrush, x + 29.5f * s, y + 4.5f * s, 15f * s, 15f * s);
                g.FillEllipse(faceBrush, x + 5f * s, y + 12f * s, 38f * s, 32f * s);

                GraphicsState leftState = g.Save();
                g.TranslateTransform(x + 16.5f * s, y + 29f * s);
                g.RotateTransform(24f);
                g.FillEllipse(darkBrush, -4.25f * s, -6.25f * s, 8.5f * s, 12.5f * s);
                g.Restore(leftState);

                GraphicsState rightState = g.Save();
                g.TranslateTransform(x + 31.5f * s, y + 29f * s);
                g.RotateTransform(-24f);
                g.FillEllipse(darkBrush, -4.25f * s, -6.25f * s, 8.5f * s, 12.5f * s);
                g.Restore(rightState);
            }

            g.Restore(clipState);
        }
    }

    void PaintHeaderBadge(Graphics g, int x, int y, string label)
    {
        Color bg = ColorAccentSoft;
        Color fg = ColorAccentText;
        if (stage == InstallerStage.Succeeded) {
            bg = ColorStatusOkBg;
            fg = ColorStatusOk;
        }
        else if (stage == InstallerStage.Failed || (stage == InstallerStage.Ready && options.Mode == InstallerMode.Uninstall)) {
            bg = ColorDangerSoft;
            fg = ColorDangerPrimary;
        }

        Size measured = TextRenderer.MeasureText(g, label, badgeFont, new Size(S(160), S(24)), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
        int bw = measured.Width + S(20);
        int bh = S(24);
        Rectangle r = new Rectangle(x, y, bw, bh);

        using (GraphicsPath path = RoundedRectF(r.X, r.Y, r.Width, r.Height, bh / 2f))
        using (var fill = new SolidBrush(bg)) {
            g.FillPath(fill, path);
        }
        TextRenderer.DrawText(g, label, badgeFont, r, fg, TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
    }

    void PaintFooterLeftMetadata(Graphics g, int margin, int footerTop)
    {
        int metaY = footerTop + S(29);
        int metaH = S(20);

        if (stage == InstallerStage.Running) {
            Rectangle r = new Rectangle(margin, metaY, S(280), metaH);
            TextRenderer.DrawText(g, "操作期间请勿关闭窗口", smallFont, r, ColorTextMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
            return;
        }

        if (stage != InstallerStage.Ready) return;

        if (options.Mode == InstallerMode.Uninstall) {
            Rectangle r = new Rectangle(margin, metaY, S(300), metaH);
            TextRenderer.DrawText(g, "保留个人数据  ·  需管理员授权", smallFont, r, ColorTextMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
            return;
        }

        string verLabel = FormatShortVersion(options.Version);
        string suffix = options.Mode == InstallerMode.Upgrade ? "·  保留个人词库" : "·  需管理员授权";
        int x = margin;
        if (!String.IsNullOrEmpty(verLabel)) {
            Size verSize = TextRenderer.MeasureText(g, verLabel, monoFont, new Size(S(260), metaH), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
            Rectangle vr = new Rectangle(x, metaY, verSize.Width + S(2), metaH);
            TextRenderer.DrawText(g, verLabel, monoFont, vr, ColorTextMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
            x = vr.Right + S(8);
        }
        Rectangle sr = new Rectangle(x, metaY, S(200), metaH);
        TextRenderer.DrawText(g, suffix, smallFont, sr, ColorTextMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
    }

    void PaintRecessedCard(Graphics g, Rectangle rect)
    {
        using (GraphicsPath path = RoundedRectF(rect.X, rect.Y, rect.Width, rect.Height, S(12)))
        using (var fill = new SolidBrush(ColorSurfaceRecessed)) {
            g.FillPath(fill, path);
        }
        using (GraphicsPath strokePath = RoundedRectF(rect.X + 0.5f, rect.Y + 0.5f, rect.Width - 1f, rect.Height - 1f, S(12)))
        using (var border = new Pen(ColorBorderSubtle, 1f)) {
            g.DrawPath(border, strokePath);
        }
    }

    void PaintCandidatePreviewStage(Graphics g, Rectangle stageRect)
    {
        PaintRecessedCard(g, stageRect);

        string leftCap = "候选窗预览  ·  默认奶油宇宙  ·  " + PreviewSummaryText();
        bool needsDownload = (selectedFontChoice == InstallerFontChoice.LxgwWenKai && !wenKaiInstalled) ||
            (selectedFontChoice == InstallerFontChoice.SourceHanSans && !sourceHanInstalled);
        string rightCap = needsDownload
            ? "未安装字体将在安装时自动下载"
            : (hasKeepExistingOption && selectedPreset == InstallerSizePreset.KeepExisting && selectedFontChoice == InstallerFontChoice.KeepExisting
                ? "沿用原有字号与缩放"
                : "安装后可在设置或状态栏随时修改");

        int innerLeft = stageRect.Left + S(24);
        int innerRight = stageRect.Right - S(24);
        int capY = stageRect.Top + S(16);
        int capH = S(20);
        Size rightMeasured = TextRenderer.MeasureText(g, rightCap, smallFont, new Size(S(280), capH), TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine);
        int rightW = Math.Min(S(252), rightMeasured.Width + S(6));
        Rectangle rightCapRect = new Rectangle(innerRight - rightW, capY, rightW, capH);
        int leftW = Math.Max(S(160), rightCapRect.Left - S(10) - innerLeft);
        Rectangle leftCapRect = new Rectangle(innerLeft, capY, leftW, capH);
        TextRenderer.DrawText(g, leftCap, smallFont, leftCapRect, ColorTextMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
        TextRenderer.DrawText(g, rightCap, smallFont, rightCapRect, ColorTextMuted, TextFormatFlags.Right | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        // Authentic Light Cosmic Cream candidate palette (docs/109).
        Color winBg = Color.FromArgb(0xFF, 0xF9, 0xEF);
        Color winHdr = Color.FromArgb(0xFF, 0xF0, 0xCA);
        Color winBorder = Color.FromArgb(0xE9, 0xD6, 0xAF);
        Color winText = Color.FromArgb(0x2B, 0x21, 0x1A);
        Color winPreedit = Color.FromArgb(0x7B, 0x5F, 0x44);
        Color winIdxMuted = Color.FromArgb(0x9C, 0x7B, 0x52);
        Color selBg = Color.FromArgb(0x3B, 0x70, 0xB2);
        Color selIdx = Color.FromArgb(0xD7, 0xE6, 0xFA);

        int pct = PreviewScalePercent();
        bool horz = selectedOrientation == 1;
        int winW = S(Math.Min(512, Math.Max(212, (horz ? 412 : 248) * pct / 100)));
        int hdrH = S(Math.Max(28, Math.Min(42, 36 * pct / 100)));
        int rowH = S(Math.Max(26, Math.Min(40, 34 * pct / 100)));
        int pad = S(6);
        int gap = S(4);
        int winH = horz ? hdrH + pad * 2 + rowH : Math.Min(stageRect.Bottom - S(18) - (stageRect.Top + S(48)), hdrH + pad * 2 + rowH * 2 + gap);
        int winX = stageRect.Left + S(24);
        int winY = stageRect.Top + S(48);

        for (int sIdx = 3; sIdx >= 1; sIdx--) {
            using (GraphicsPath sp = RoundedRectF(winX, winY + S(sIdx * 2), winW, winH, S(10)))
            using (var sb = new SolidBrush(Color.FromArgb(8, 0, 0, 0))) {
                g.FillPath(sb, sp);
            }
        }

        using (GraphicsPath winPath = RoundedRectF(winX, winY, winW, winH, S(10))) {
            using (var fill = new SolidBrush(winBg)) {
                g.FillPath(fill, winPath);
            }

            GraphicsState saved = g.Save();
            g.SetClip(winPath);

            using (var hb = new SolidBrush(winHdr)) {
                g.FillRectangle(hb, winX, winY, winW, hdrH);
            }
            using (var sep = new Pen(winBorder, 1f)) {
                g.DrawLine(sep, winX, winY + hdrH, winX + winW, winY + hdrH);
            }

            float textPx = Math.Max(11f, Math.Min(17f, 15f * pct / 100f)) * uiScale;
            float preeditPx = Math.Max(10.5f, Math.Min(15f, 13f * pct / 100f)) * uiScale;
            float idxPx = Math.Max(10f, Math.Min(14f, 12f * pct / 100f)) * uiScale;

            string previewCandFamily = PreviewFontFamily();
            using (var preFont = new Font("Microsoft YaHei UI", preeditPx, FontStyle.Regular, GraphicsUnit.Pixel))
            using (var candFont = new Font(previewCandFamily, textPx, FontStyle.Regular, GraphicsUnit.Pixel))
            using (var candBoldFont = new Font(previewCandFamily, textPx, FontStyle.Bold, GraphicsUnit.Pixel))
            using (var idxFont = new Font(monoFontFamily, idxPx, FontStyle.Regular, GraphicsUnit.Pixel))
            using (var idxBoldFont = new Font(monoFontFamily, idxPx, FontStyle.Bold, GraphicsUnit.Pixel)) {
                Rectangle preRect = new Rectangle(winX + S(14), winY, winW - S(46), hdrH);
                TextRenderer.DrawText(g, "ni'hao", preFont, preRect, winPreedit, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                PaintSaturnEmblem(g, winX + winW - S(32), winY + (hdrH - S(14)) / 2);

                int contentTop = winY + hdrH + pad;
                if (horz) {
                    string[] words = new string[] { "你好", "你号", "拟好", "你" };
                    int slotX = winX + S(8);
                    int availRight = winX + winW - S(8);
                    for (int i = 0; i < words.Length; i++) {
                        bool sel = i == 0;
                        string idxStr = (i + 1).ToString();
                        Size iSize = TextRenderer.MeasureText(g, idxStr, sel ? idxBoldFont : idxFont, new Size(S(40), rowH), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
                        Size wSize = TextRenderer.MeasureText(g, words[i], sel ? candBoldFont : candFont, new Size(S(140), rowH), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
                        int hPad = S(sel ? 14 : 11);
                        int innerGap = S(7);
                        int slotW = hPad * 2 + iSize.Width + innerGap + wSize.Width;
                        if (slotX + slotW > availRight) break;

                        Rectangle slot = new Rectangle(slotX, contentTop, slotW, rowH);
                        if (sel) {
                            using (GraphicsPath selPath = RoundedRectF(slot.X, slot.Y, slot.Width, slot.Height, S(7)))
                            using (var selBrush = new SolidBrush(selBg)) {
                                g.FillPath(selBrush, selPath);
                            }
                        }

                        Rectangle iRect = new Rectangle(slot.Left + hPad, slot.Top, iSize.Width + S(2), slot.Height);
                        Rectangle wRect = new Rectangle(iRect.Right + innerGap - S(2), slot.Top, wSize.Width + S(4), slot.Height);
                        TextRenderer.DrawText(g, idxStr, sel ? idxBoldFont : idxFont, iRect, sel ? selIdx : winIdxMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                        TextRenderer.DrawText(g, words[i], sel ? candBoldFont : candFont, wRect, sel ? Color.White : winText, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);

                        slotX += slotW + S(6);
                    }
                }
                else {
                    string[] words = new string[] { "你好", "你号" };
                    for (int i = 0; i < words.Length; i++) {
                        int ry = contentTop + i * (rowH + gap);
                        if (ry + rowH > winY + winH - 2) break;
                        bool sel = i == 0;
                        Rectangle rowRect = new Rectangle(winX + pad, ry, winW - pad * 2, rowH);
                        if (sel) {
                            using (GraphicsPath selPath = RoundedRectF(rowRect.X, rowRect.Y, rowRect.Width, rowRect.Height, S(7)))
                            using (var selBrush = new SolidBrush(selBg)) {
                                g.FillPath(selBrush, selPath);
                            }
                        }

                        string idxStr = (i + 1).ToString();
                        Rectangle iRect = new Rectangle(rowRect.Left + S(12), rowRect.Top, S(16), rowRect.Height);
                        Rectangle wRect = new Rectangle(iRect.Right + S(6), rowRect.Top, rowRect.Right - iRect.Right - S(16), rowRect.Height);
                        TextRenderer.DrawText(g, idxStr, sel ? idxBoldFont : idxFont, iRect, sel ? selIdx : winIdxMuted, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                        TextRenderer.DrawText(g, words[i], sel ? candBoldFont : candFont, wRect, sel ? Color.White : winText, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
                    }
                }
            }

            g.Restore(saved);
        }

        using (GraphicsPath borderPath = RoundedRectF(winX + 0.5f, winY + 0.5f, winW - 1f, winH - 1f, S(10)))
        using (var border = new Pen(winBorder, 1f)) {
            g.DrawPath(border, borderPath);
        }
    }

    void PaintSaturnEmblem(Graphics g, int x, int y)
    {
        float cx = x + S(10);
        float cy = y + S(7);
        float pr = 5f * uiScale;
        using (var body = new SolidBrush(Color.FromArgb(0x3B, 0x70, 0xB2))) {
            g.FillEllipse(body, cx - pr, cy - pr, pr * 2f, pr * 2f);
        }
        GraphicsState saved = g.Save();
        g.TranslateTransform(cx, cy);
        g.RotateTransform(-18f);
        using (var ringPen = new Pen(Color.FromArgb(0xD9, 0x9B, 0x26), Math.Max(1.2f, 1.4f * uiScale))) {
            g.DrawEllipse(ringPen, -9f * uiScale, -2.5f * uiScale, 18f * uiScale, 5f * uiScale);
        }
        g.Restore(saved);
    }

    void PaintUninstallReadyBody(Graphics g, int margin, int headerH, int contentW)
    {
        Rectangle introRect = new Rectangle(margin, headerH + S(32), contentW, S(44));
        TextRenderer.DrawText(
            g,
            statusMessage ?? "卸载将立即停止后台输入引擎，并从当前用户的 Windows 语言列表中移出本输入法。",
            bodyFont,
            introRect,
            ColorTextPrimary,
            TextFormatFlags.Left | TextFormatFlags.Top | TextFormatFlags.WordBreak | TextFormatFlags.NoPrefix
        );

        Rectangle cardRect = new Rectangle(margin, headerH + S(88), contentW, S(110));
        PaintRecessedCard(g, cardRect);

        PaintCheckBullet(g, cardRect.Left + S(24), cardRect.Top + S(22), cardRect.Width - S(48), "保留您的个人学习词库、自定义短语与外观配置，重装后自动恢复");
        PaintCheckBullet(g, cardRect.Left + S(24), cardRect.Top + S(62), cardRect.Width - S(48), "若个别已打开的应用仍占用旧组件，将在下次重启系统时自动清理");
    }

    void PaintRunningBody(Graphics g, int margin, int headerH, int contentW)
    {
        int top = headerH + S(34);
        Rectangle headRect = new Rectangle(margin, top, contentW - S(72), S(26));
        TextRenderer.DrawText(g, headlineText ?? "", sectionHeadFont, headRect, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        Rectangle pctRect = new Rectangle(margin + contentW - S(64), top, S(64), S(26));
        TextRenderer.DrawText(g, progressPercent + "%", monoBoldFont, pctRect, ColorAccentText, TextFormatFlags.Right | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);

        Rectangle detailRect = new Rectangle(margin, top + S(32), contentW, S(24));
        TextRenderer.DrawText(g, statusMessage ?? "", smallFont, detailRect, ColorTextSecondary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        PaintProgressBar(g, margin, top + S(68), contentW, S(6));

        Rectangle stepsRect = new Rectangle(margin, top + S(98), contentW, S(156));
        PaintRecessedCard(g, stepsRect);

        int rowTop = stepsRect.Top + S(20);
        int rowPitch = S(40);
        for (int i = 0; i < stepTitles.Length; i++) {
            PaintStepRow(g, stepsRect.Left + S(24), rowTop + i * rowPitch, stepsRect.Width - S(48), S(32), i, stepTitles[i]);
        }
    }

    void PaintSucceededBody(Graphics g, int margin, int headerH, int contentW)
    {
        int top = headerH + S(34);
        Rectangle headRect = new Rectangle(margin, top, contentW, S(28));
        TextRenderer.DrawText(g, headlineText ?? "", sectionHeadFont, headRect, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        Rectangle subRect = new Rectangle(margin, top + S(32), contentW, S(24));
        TextRenderer.DrawText(g, statusMessage ?? "", smallFont, subRect, ColorTextSecondary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        Rectangle cardRect = new Rectangle(margin, top + S(74), contentW, S(112));
        PaintRecessedCard(g, cardRect);

        if (options.Mode == InstallerMode.Uninstall) {
            PaintCheckBullet(g, cardRect.Left + S(24), cardRect.Top + S(22), cardRect.Width - S(48), "您的个人学习词库、自定义短语与外观配置已完整保留");
            PaintCheckBullet(g, cardRect.Left + S(24), cardRect.Top + S(62), cardRect.Width - S(48), rebootScheduled ? "系统注册已移除，残留占用文件将在下次重启后自动删除" : "系统程序目录、开机启动项与 TSF 注册已完成清理");
        }
        else {
            PaintShortcutRow(g, cardRect.Left + S(24), cardRect.Top + S(20), cardRect.Width - S(48));
            PaintCheckBullet(g, cardRect.Left + S(24), cardRect.Top + S(64), cardRect.Width - S(48), "输入引擎全程零联网  ·  个人词库本地 DPAPI 加密存储");
        }

        if (!String.IsNullOrEmpty(noteText)) {
            Rectangle noteRect = new Rectangle(margin, cardRect.Bottom + S(14), contentW, S(42));
            using (GraphicsPath np = RoundedRectF(noteRect.X, noteRect.Y, noteRect.Width, noteRect.Height, S(10)))
            using (var nb = new SolidBrush(ColorWarnSoft)) {
                g.FillPath(nb, np);
            }
            Rectangle nTextRect = new Rectangle(noteRect.Left + S(16), noteRect.Top + S(4), noteRect.Width - S(32), noteRect.Height - S(8));
            TextRenderer.DrawText(g, noteText, smallFont, nTextRect, ColorWarnText, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.WordBreak | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
        }
    }

    void PaintFailedBody(Graphics g, int margin, int headerH, int contentW)
    {
        int top = headerH + S(34);
        Rectangle headRect = new Rectangle(margin, top, contentW, S(28));
        TextRenderer.DrawText(g, headlineText ?? "", sectionHeadFont, headRect, ColorDangerPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);

        Rectangle msgRect = new Rectangle(margin, top + S(34), contentW, S(44));
        TextRenderer.DrawText(g, statusMessage ?? "", bodyFont, msgRect, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.Top | TextFormatFlags.WordBreak | TextFormatFlags.NoPrefix);

        Rectangle diagRect = new Rectangle(margin, top + S(88), contentW, S(114));
        using (GraphicsPath fillPath = RoundedRectF(diagRect.X, diagRect.Y, diagRect.Width, diagRect.Height, S(12)))
        using (var fill = new SolidBrush(ColorDangerSoft)) {
            g.FillPath(fill, fillPath);
        }
        using (GraphicsPath strokePath = RoundedRectF(diagRect.X + 0.5f, diagRect.Y + 0.5f, diagRect.Width - 1f, diagRect.Height - 1f, S(12)))
        using (var border = new Pen(ColorDangerBorder, 1f)) {
            g.DrawPath(border, strokePath);
        }

        string detailCopy = !String.IsNullOrEmpty(noteText)
            ? noteText
            : "系统原有状态未受损或已尝试自动回滚。可点击左下角“查看日志”排查详情，或复制诊断信息后重试。";
        Rectangle textRect = new Rectangle(diagRect.Left + S(20), diagRect.Top + S(16), diagRect.Width - S(40), diagRect.Height - S(32));
        TextRenderer.DrawText(g, detailCopy, smallFont, textRect, ColorDangerPrimary, TextFormatFlags.Left | TextFormatFlags.Top | TextFormatFlags.WordBreak | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
    }

    void PaintShortcutRow(Graphics g, int x, int y, int w)
    {
        int rowH = S(28);
        int curX = x;
        curX = DrawInlineText(g, "按", smallFont, ColorTextSecondary, curX, y, rowH) + S(8);
        curX = DrawKeycap(g, "Win", curX, y, rowH) + S(6);
        curX = DrawInlineText(g, "+", monoFont, ColorTextMuted, curX, y, rowH) + S(6);
        curX = DrawKeycap(g, "空格", curX, y, rowH) + S(8);
        curX = DrawInlineText(g, "或", smallFont, ColorTextSecondary, curX, y, rowH) + S(8);
        curX = DrawKeycap(g, "Ctrl", curX, y, rowH) + S(6);
        curX = DrawInlineText(g, "+", monoFont, ColorTextMuted, curX, y, rowH) + S(6);
        curX = DrawKeycap(g, "Shift", curX, y, rowH) + S(8);

        int remW = Math.Max(40, x + w - curX);
        Rectangle tailRect = new Rectangle(curX, y, remW, rowH);
        TextRenderer.DrawText(g, "切换到「" + (options.ProductName ?? "") + "」", smallFont, tailRect, ColorTextPrimary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
    }

    int DrawInlineText(Graphics g, string text, Font font, Color color, int x, int y, int h)
    {
        Size sz = TextRenderer.MeasureText(g, text, font, new Size(S(200), h), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
        Rectangle r = new Rectangle(x, y, sz.Width + S(2), h);
        TextRenderer.DrawText(g, text, font, r, color, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
        return x + sz.Width;
    }

    int DrawKeycap(Graphics g, string text, int x, int y, int rowH)
    {
        Size sz = TextRenderer.MeasureText(g, text, monoBoldFont, new Size(S(120), rowH), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine);
        int capW = sz.Width + S(18);
        int capH = S(26);
        int capY = y + (rowH - capH) / 2;

        using (GraphicsPath fillPath = RoundedRectF(x, capY, capW, capH, S(6)))
        using (var fill = new SolidBrush(ColorSegActiveBg)) {
            g.FillPath(fill, fillPath);
        }
        using (GraphicsPath strokePath = RoundedRectF(x + 0.5f, capY + 0.5f, capW - 1f, capH - 1f, S(6)))
        using (var border = new Pen(ColorSegActiveBorder, 1f)) {
            g.DrawPath(border, strokePath);
        }
        Rectangle r = new Rectangle(x, capY, capW, capH);
        TextRenderer.DrawText(g, text, monoBoldFont, r, ColorTextPrimary, TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix);
        return x + capW;
    }

    void PaintCheckBullet(Graphics g, int x, int y, int w, string text)
    {
        int iconSize = S(16);
        int iconY = y + S(3);
        using (var pen = new Pen(ColorStatusOk, Math.Max(1.6f, 1.8f * uiScale))) {
            pen.StartCap = LineCap.Round;
            pen.EndCap = LineCap.Round;
            pen.LineJoin = LineJoin.Round;
            g.DrawLine(pen, x + S(2), iconY + S(8), x + S(6), iconY + S(12));
            g.DrawLine(pen, x + S(6), iconY + S(12), x + iconSize - S(2), iconY + S(4));
        }

        Rectangle r = new Rectangle(x + S(26), y, Math.Max(40, w - S(26)), S(24));
        TextRenderer.DrawText(g, text, smallFont, r, ColorTextSecondary, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
    }

    void PaintStepRow(Graphics g, int x, int y, int w, int h, int index, string label)
    {
        bool done = stage == InstallerStage.Succeeded || (activeStep > index && stage != InstallerStage.Ready);
        bool current = stage == InstallerStage.Running && activeStep == index;
        bool failedHere = stage == InstallerStage.Failed && activeStep == index;

        int dotSize = S(22);
        int dotY = y + (h - dotSize) / 2;

        if (done) {
            using (var fill = new SolidBrush(ColorStatusOk)) {
                g.FillEllipse(fill, x, dotY, dotSize, dotSize);
            }
            using (var pen = new Pen(Color.White, Math.Max(1.7f, 1.9f * uiScale))) {
                pen.StartCap = LineCap.Round;
                pen.EndCap = LineCap.Round;
                pen.LineJoin = LineJoin.Round;
                g.DrawLine(pen, x + dotSize * 0.27f, dotY + dotSize * 0.52f, x + dotSize * 0.44f, dotY + dotSize * 0.69f);
                g.DrawLine(pen, x + dotSize * 0.44f, dotY + dotSize * 0.69f, x + dotSize * 0.74f, dotY + dotSize * 0.34f);
            }
        }
        else if (failedHere) {
            using (var fill = new SolidBrush(ColorDangerPrimary)) {
                g.FillEllipse(fill, x, dotY, dotSize, dotSize);
            }
        }
        else if (current) {
            using (var soft = new SolidBrush(ColorAccentSoft)) {
                g.FillEllipse(soft, x, dotY, dotSize, dotSize);
            }
            using (var ring = new Pen(ColorAccentPrimary, Math.Max(1.8f, 2f * uiScale))) {
                g.DrawEllipse(ring, x + 0.5f, dotY + 0.5f, dotSize - 1f, dotSize - 1f);
            }
            float core = 8f * uiScale;
            float offset = (dotSize - core) * 0.5f;
            using (var coreBrush = new SolidBrush(ColorAccentPrimary)) {
                g.FillEllipse(coreBrush, x + offset, dotY + offset, core, core);
            }
        }
        else {
            using (var pen = new Pen(ColorSegActiveBorder, Math.Max(1.3f, 1.5f * uiScale))) {
                g.DrawEllipse(pen, x + 0.5f, dotY + 0.5f, dotSize - 1f, dotSize - 1f);
            }
        }

        Color textCol = current ? ColorTextPrimary : (done ? ColorTextSecondary : (failedHere ? ColorDangerPrimary : ColorTextMuted));
        Font rowFont = current ? bodyBoldFont : bodyFont;
        Rectangle textRect = new Rectangle(x + dotSize + S(14), y, Math.Max(40, w - dotSize - S(14)), h);
        TextRenderer.DrawText(g, label, rowFont, textRect, textCol, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
    }

    void PaintProgressBar(Graphics g, int x, int y, int w, int h)
    {
        using (GraphicsPath trackPath = RoundedRectF(x, y, w, h, h * 0.5f))
        using (var trackBrush = new SolidBrush(ColorTrackBg)) {
            g.FillPath(trackBrush, trackPath);
        }
        if (progressPercent <= 0) return;

        float fillW = Math.Max(h, w * Math.Min(100, progressPercent) / 100f);
        Color barColor = stage == InstallerStage.Succeeded ? ColorStatusOk : (stage == InstallerStage.Failed ? ColorDangerPrimary : ColorAccentPrimary);
        using (GraphicsPath barPath = RoundedRectF(x, y, Math.Min(w, fillW), h, h * 0.5f))
        using (var barBrush = new SolidBrush(barColor)) {
            g.FillPath(barBrush, barPath);
        }
    }

    int PreviewScalePercent()
    {
        if (selectedPreset == InstallerSizePreset.KeepExisting && options.ExistingAppearance != null && options.ExistingAppearance.Exists)
            return options.ExistingAppearance.UiScale;
        if (selectedPreset == InstallerSizePreset.Compact) return 85;
        if (selectedPreset == InstallerSizePreset.Large) return 110;
        return 100;
    }

    string PreviewSummaryText()
    {
        int scale = PreviewScalePercent();
        if (selectedPreset == InstallerSizePreset.KeepExisting && options.ExistingAppearance != null && options.ExistingAppearance.Exists)
            return "保持现有 (" + scale + "%)";
        if (selectedPreset == InstallerSizePreset.Compact) return "紧凑 (" + scale + "%)";
        if (selectedPreset == InstallerSizePreset.Large) return "舒展 (" + scale + "%)";
        return "标准 (" + scale + "%)";
    }

    string PreviewFontFamily()
    {
        if (selectedFontChoice == InstallerFontChoice.SystemYaHei) return "Microsoft YaHei UI";
        if (selectedFontChoice == InstallerFontChoice.SourceHanSans) return sourceHanPreviewFamily;
        if (selectedFontChoice == InstallerFontChoice.KeepExisting && options.ExistingAppearance != null && options.ExistingAppearance.Exists) {
            return ResolveAvailableFont(options.ExistingAppearance.Font, "Microsoft YaHei UI");
        }
        return candidateFontFamily;
    }

    string HeaderSubtitleText()
    {
        if (stage == InstallerStage.Succeeded) {
            return options.Mode == InstallerMode.Uninstall
                ? "输入法已从当前系统安全移除"
                : "Windows 11 x64 安装包  ·  本地引擎与候选字体就绪";
        }
        if (stage == InstallerStage.Running) {
            return options.Mode == InstallerMode.Uninstall
                ? "正在安全清理系统注册与程序文件"
                : "Windows 11 x64 安装包  ·  正在写入系统组件";
        }

        switch (options.Mode) {
            case InstallerMode.Upgrade:
                return String.IsNullOrEmpty(options.InstalledVersionHint)
                    ? "检测到已安装的旧版本，可直接覆盖升级并保留个人词库与设置"
                    : "检测到已安装旧版（" + options.InstalledVersionHint + "），直接覆盖升级并保留个人词库与设置";
            case InstallerMode.Repair:
                return "当前版本已安装，将校验核心文件与输入法注册（保留个人词库）";
            case InstallerMode.Uninstall:
                return "移除系统程序文件、开机启动项与 TSF 输入法注册";
            default:
                return "Windows 11 x64 安装包  ·  内含词库、本地模型与 VC++ 运行库";
        }
    }

    internal static string FormatShortVersion(string version)
    {
        if (String.IsNullOrEmpty(version)) return "";
        string trimmed = version.Trim();
        if (trimmed.Length == 0) return "";
        if (IsDateBuildVersion(trimmed)) {
            int dash = trimmed.IndexOf('-');
            string datePart = trimmed.Substring(0, dash);
            string hashPart = trimmed.Substring(dash + 1);
            if (hashPart.Length > 8) hashPart = hashPart.Substring(0, 8);
            return "v" + datePart + " · " + hashPart.ToLowerInvariant();
        }
        if ((trimmed[0] == 'v' || trimmed[0] == 'V') && trimmed.Length > 1 && Char.IsDigit(trimmed[1])) {
            return "v" + trimmed.Substring(1);
        }
        if (Char.IsDigit(trimmed[0])) {
            return "v" + trimmed;
        }
        return trimmed;
    }

    static bool IsDateBuildVersion(string value)
    {
        if (value.Length < 12) return false;
        if (value[4] != '.' || value[7] != '.' || value[10] != '-') return false;
        int[] digitIndices = { 0, 1, 2, 3, 5, 6, 8, 9 };
        foreach (int idx in digitIndices) {
            if (!Char.IsDigit(value[idx])) return false;
        }
        return true;
    }

    static string TitleFor(InstallerDialogOptions opts)
    {
        switch (opts.Mode) {
            case InstallerMode.Upgrade: return "更新 · " + opts.ProductName;
            case InstallerMode.Repair: return "修复 · " + opts.ProductName;
            case InstallerMode.Uninstall: return "卸载 · " + opts.ProductName;
            default: return "安装 · " + opts.ProductName;
        }
    }

    static string[] StepTitlesFor(InstallerMode mode)
    {
        if (mode == InstallerMode.Uninstall) {
            return new string[] {
                "停止输入法引擎并移除当前用户列表项",
                "注销系统输入法注册与程序目录",
                "清理开始菜单与自启动配置"
            };
        }
        if (mode == InstallerMode.Upgrade) {
            return new string[] {
                "停止旧版本输入引擎并校验更新包",
                "部署新版程序文件、候选字体与系统输入法注册",
                "启用语言列表、开机自启并恢复本地引擎"
            };
        }
        return new string[] {
            "校验安装包完整性、运行环境与所选字体",
            "部署程序文件、候选字体与系统输入法注册",
            "启用语言列表、开机自启并启动本地引擎"
        };
    }

    static string ReadyActionLabel(InstallerMode mode)
    {
        switch (mode) {
            case InstallerMode.Upgrade: return "立即更新";
            case InstallerMode.Repair: return "开始修复";
            case InstallerMode.Uninstall: return "开始卸载";
            default: return "开始安装";
        }
    }

    static string RunningHeadline(InstallerMode mode)
    {
        switch (mode) {
            case InstallerMode.Upgrade: return "正在更新到最新版本…";
            case InstallerMode.Repair: return "正在修复当前安装…";
            case InstallerMode.Uninstall: return "正在卸载输入法…";
            default: return "正在部署程序与输入法服务…";
        }
    }

    static string SucceededHeadline(InstallerMode mode)
    {
        switch (mode) {
            case InstallerMode.Upgrade: return "更新完成，已切换至最新版本";
            case InstallerMode.Repair: return "修复完成，输入法已恢复正常";
            case InstallerMode.Uninstall: return "卸载完成";
            default: return "安装完成，现在可以开始输入了";
        }
    }

    static string SucceededDetail(InstallerMode mode)
    {
        if (mode == InstallerMode.Uninstall) return "系统清理已完成，您的个人学习词库与外观设置已完整保留。";
        return "本地推理引擎已在后台就绪，所选候选字体已激活。";
    }

    static string FirstLine(string text)
    {
        if (String.IsNullOrEmpty(text)) return "";
        int nl = text.IndexOf('\n');
        return nl < 0 ? text.Trim() : text.Substring(0, nl).Trim();
    }

    static string RestLines(string text)
    {
        if (String.IsNullOrEmpty(text)) return null;
        int nl = text.IndexOf('\n');
        if (nl < 0 || nl + 1 >= text.Length) return null;
        string rest = text.Substring(nl + 1).Trim();
        return rest.Length == 0 ? null : rest;
    }

    static string TryInferLatestLog(InstallerMode mode)
    {
        try {
            string prefix = mode == InstallerMode.Uninstall ? "MaNongIme-Uninstall-" : "MaNongIme-Setup-";
            string fileName = mode == InstallerMode.Uninstall ? "uninstall.log" : "setup.log";
            DirectoryInfo newest = null;
            foreach (string dir in Directory.GetDirectories(Path.GetTempPath(), prefix + "*")) {
                string candidate = Path.Combine(dir, fileName);
                if (!File.Exists(candidate)) continue;
                var info = new DirectoryInfo(dir);
                if (newest == null || info.LastWriteTimeUtc > newest.LastWriteTimeUtc) newest = info;
            }
            return newest == null ? null : Path.Combine(newest.FullName, fileName);
        }
        catch (Exception) {
            return null;
        }
    }
}

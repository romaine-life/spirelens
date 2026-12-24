using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using Godot;

namespace SpireLens.Core;

/// <summary>
/// Puts a Godot image on the system clipboard. Windows takes it in-process
/// (<see cref="WindowsImageClipboard"/>). On Linux the program that copied an
/// image has to stay alive to serve it, so wl-copy (Wayland) or xclip (X11)
/// holds it: both take the PNG on stdin and go to the background themselves.
/// </summary>
internal static class ImageClipboard
{
    private const int HelperTimeoutMilliseconds = 3000;

    // Steam's container shows the host's programs here rather than on PATH.
    private const string ContainerHostBin = "/run/host/usr/bin";

    public static bool TrySetImage(Image image, out string error)
    {
        if (OperatingSystem.IsWindows())
            return WindowsImageClipboard.TrySetImage(image, out error);

        if (!OperatingSystem.IsLinux())
        {
            error = "Image clipboard export is available only on Windows and Linux.";
            return false;
        }

        if (image == null || image.GetWidth() <= 0 || image.GetHeight() <= 0)
        {
            error = "The captured stats image was empty.";
            return false;
        }

        return TrySetPng(image.SavePngToBuffer(), out error);
    }

    internal static bool TrySetPng(byte[] png, out string error)
    {
        error = "Copying an image needs wl-clipboard (Wayland) or xclip (X11) installed.";
        var wayland = !string.IsNullOrEmpty(System.Environment.GetEnvironmentVariable("WAYLAND_DISPLAY"));
        foreach (var (tool, arguments) in Helpers(wayland))
        {
            var path = Find(tool);
            if (path == null) continue;
            if (TryRun(path, arguments, png, out error)) return true;
        }

        return false;
    }

    /// <summary>The helpers to try, the session's own kind first.</summary>
    internal static IEnumerable<(string Tool, string[] Arguments)> Helpers(bool wayland)
    {
        if (wayland) yield return ("wl-copy", new[] { "--type", "image/png" });
        yield return ("xclip", new[] { "-selection", "clipboard", "-t", "image/png", "-i" });
    }

    private static string? Find(string tool)
    {
        var path = System.Environment.GetEnvironmentVariable("PATH") ?? "";
        foreach (var dir in (path + Path.PathSeparator + ContainerHostBin).Split(Path.PathSeparator))
        {
            if (dir.Length == 0) continue;
            var candidate = Path.Combine(dir, tool);
            if (File.Exists(candidate)) return candidate;
        }

        return null;
    }

    private static bool TryRun(string path, string[] arguments, byte[] png, out string error)
    {
        try
        {
            // stdout and stderr are not redirected: the copy left in the
            // background would hold those pipes open.
            var start = new ProcessStartInfo(path)
            {
                UseShellExecute = false,
                RedirectStandardInput = true,
            };
            foreach (var argument in arguments) start.ArgumentList.Add(argument);
            using var process = Process.Start(start)!;
            process.StandardInput.BaseStream.Write(png);
            process.StandardInput.Close();
            if (!process.WaitForExit(HelperTimeoutMilliseconds))
            {
                error = $"{path} did not finish.";
                return false;
            }

            error = process.ExitCode == 0 ? "" : $"{path} exited with code {process.ExitCode}.";
            return process.ExitCode == 0;
        }
        catch (Exception exception) when (exception is Win32Exception or IOException)
        {
            error = $"Could not run {path}: {exception.Message}";
            return false;
        }
    }
}

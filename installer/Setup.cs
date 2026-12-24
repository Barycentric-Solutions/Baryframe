// Small per-user installer for the verified Baryframe release folder.
// Build with build_setup.py. The ZIP is appended to this program after compilation.
using System;
using System.Collections.Generic;
using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text;
using System.Windows.Forms;
using System.Diagnostics;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

static class Setup
{
    const string Release = "@RELEASE@";
    const string PayloadHash = "@PAYLOAD_HASH@";
    const long PayloadLength = @PAYLOAD_LENGTH@L;
    const string ManifestHash = "@MANIFEST_HASH@";
    const string RuntimePinsHash = "@RUNTIME_PINS_HASH@";
    const string DesktopHash = "b6e8d73eac111188ad50d93126d2ed7882f600a694f5ec3caccf5f3cc5a48705";
    const string CliHash = "9e876be2531d733114db3f9ec9c1b870aa3dc3d538ef1a0b0aeb474465f03329";

    static string Hash(Stream input)
    {
        using (SHA256 sha = SHA256.Create())
            return BitConverter.ToString(sha.ComputeHash(input)).Replace("-", "").ToLowerInvariant();
    }

    static string Output(string root, string relative)
    {
        if (relative.Length == 0 || relative.Contains(":") || relative.Contains("\\") ||
            Path.IsPathRooted(relative)) throw new InvalidDataException("Invalid package path.");
        foreach (string segment in relative.Split('/'))
            if (segment.Length == 0 || segment == "." || segment == ".." || segment.EndsWith(".") || segment.EndsWith(" "))
                throw new InvalidDataException("Invalid package path.");
        string path = Path.GetFullPath(Path.Combine(root, relative));
        if (!path.StartsWith(root + "\\", StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Invalid package location.");
        return path;
    }

    static void Verify(string root, HashSet<string> extracted)
    {
        string manifest = Output(root, "SHA256SUMS.txt");
        using (var input = File.OpenRead(manifest))
            if (Hash(input) != ManifestHash) throw new InvalidDataException("Manifest checksum mismatch.");
        extracted.Remove(manifest);
        foreach (var line in File.ReadLines(manifest, Encoding.UTF8))
        {
            if (line.Length < 67 || line.Substring(64, 2) != "  ")
                throw new InvalidDataException("Malformed package manifest.");
            string path = Output(root, line.Substring(66));
            if (!extracted.Remove(path)) throw new InvalidDataException("Missing or duplicate package file.");
            using (var input = File.OpenRead(path))
                if (Hash(input) != line.Substring(0, 64)) throw new InvalidDataException("Checksum mismatch: " + Path.GetFileName(path));
        }
        if (extracted.Count != 0 || !File.Exists(Output(root, "baryframe.exe")) || !File.Exists(Output(root, "baryframe-cli.exe")))
            throw new InvalidDataException("Unexpected package contents.");
        // Double-check the exact provider-free minimal runtime inventory in the verified stage.
        string runtimePins = Output(root, "docs/runtime-pins.sha256");
        FileHash(runtimePins, RuntimePinsHash);
        string runtime = Output(root, "runtime");
        var runtimeFiles = new HashSet<string>(Directory.GetFiles(runtime, "*", SearchOption.AllDirectories),
            StringComparer.OrdinalIgnoreCase);
        foreach (var line in File.ReadLines(runtimePins, Encoding.UTF8))
        {
            if (line.Length < 67 || line.Substring(64, 2) != "  ")
                throw new InvalidDataException("Malformed runtime pins.");
            string path = Output(runtime, line.Substring(66));
            if (!runtimeFiles.Remove(path)) throw new InvalidDataException("Missing or duplicate runtime pin.");
            FileHash(path, line.Substring(0, 64));
        }
        if (runtimeFiles.Count != 0 || Directory.GetFiles(runtime, "*", SearchOption.AllDirectories).Length != 12)
            throw new InvalidDataException("Unexpected minimal runtime files.");
    }

    static void Install(string target)
    {
        target = Path.GetFullPath(target);
        string parent = Path.GetDirectoryName(target);
        if (String.IsNullOrEmpty(parent) || !Directory.Exists(parent) || target.StartsWith(@"\\"))
            throw new IOException("Choose an existing local parent folder.");
        var volume = new DriveInfo(Path.GetPathRoot(target));
        if (volume.DriveType == DriveType.Network || volume.DriveFormat != "NTFS")
            throw new IOException("The VM needs a local NTFS disk.");
        if (Directory.Exists(target) || File.Exists(target))
            throw new IOException("The destination already exists. Choose a new folder to keep existing projects safe.");
        string stage = Path.Combine(parent, ".bf-" + Guid.NewGuid().ToString("N"));
        string temp = stage + ".zip";
        var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        bool created = false;
        try
        {
            using (var self = File.OpenRead(Application.ExecutablePath))
            using (var payload = new FileStream(temp, FileMode.CreateNew, FileAccess.ReadWrite,
                                                 FileShare.None, 131072, FileOptions.DeleteOnClose))
            {
                self.Seek(-PayloadLength, SeekOrigin.End);
                self.CopyTo(payload);
                payload.Position = 0;
                if (Hash(payload) != PayloadHash) throw new InvalidDataException("Setup is damaged. Check its SHA-256 and try again.");
                payload.Position = 0;
                Directory.CreateDirectory(stage);
                created = true;
                using (var zip = new ZipArchive(payload, ZipArchiveMode.Read, true))
                {
                    foreach (var item in zip.Entries)
                    {
                        string path = Output(stage, item.FullName);
                        if (!names.Add(path)) throw new InvalidDataException("Duplicate file in package.");
                        Directory.CreateDirectory(Path.GetDirectoryName(path));
                        using (var from = item.Open())
                        using (var to = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                            from.CopyTo(to);
                    }
                }
            }
            Verify(stage, names);
            Directory.Move(stage, target);
            created = false;
        }
        finally
        {
            if (created && Directory.Exists(stage)) {
                string resolved = Path.GetFullPath(stage);
                string root = Path.GetFullPath(parent).TrimEnd('\\') + "\\";
                if (!resolved.StartsWith(root, StringComparison.OrdinalIgnoreCase) ||
                    !Path.GetFileName(resolved).StartsWith(".bf-", StringComparison.Ordinal))
                    throw new IOException("Unexpected staging location.");
                Directory.Delete(resolved, true);
            }
        }
    }

    // Reject linked paths when verifying staged runtime and existing-client metadata.
    static void NoReparse(string path)
    {
        string absolute = Path.GetFullPath(path);
        for (string at = absolute; !String.IsNullOrEmpty(at); at = Path.GetDirectoryName(at))
            if ((File.GetAttributes(at) & FileAttributes.ReparsePoint) != 0)
                throw new IOException("Linked paths are not accepted for verification.");
    }

    static bool AbsoluteLocal(string path)
    {
        return path.Length >= 3 && Char.IsLetter(path[0]) && path[1] == ':' &&
               (path[2] == '\\' || path[2] == '/');
    }

    static void FileHash(string path, string expected)
    {
        NoReparse(path);
        using (var input = File.OpenRead(path))
            if (Hash(input) != expected) throw new InvalidDataException("Checksum mismatch: " + Path.GetFileName(path));
    }

    static string Quoted(string value)
    {
        if (value.Contains("\"")) throw new IOException("Unexpected quote in path.");
        return "\"" + value.TrimEnd('\\') + "\"";
    }

    static string Bounded(StreamReader reader, int maximum)
    {
        var buf = new char[2048];
        var value = new StringBuilder();
        for (int n; (n = reader.Read(buf, 0, buf.Length)) != 0;)
        {
            if (value.Length + n > maximum) return null;
            value.Append(buf, 0, n);
        }
        return value.ToString();
    }

    static string Metadata(string exe, string words, string scratch, int timeout, out int code)
    {
        if (!Path.IsPathRooted(exe) || !File.Exists(exe)) throw new IOException("Client executable is missing.");
        var info = new ProcessStartInfo(exe, words);
        info.UseShellExecute = false;
        info.CreateNoWindow = true;
        info.WorkingDirectory = scratch;
        info.RedirectStandardInput = true;
        info.RedirectStandardOutput = true;
        info.RedirectStandardError = true;
        info.EnvironmentVariables.Clear();
        foreach (var name in new string[] {"SYSTEMROOT","WINDIR","USERPROFILE","APPDATA","LOCALAPPDATA","SYSTEMDRIVE",
            "COMSPEC","PROGRAMDATA","PROGRAMFILES","USERNAME","USERDOMAIN","HOMEDRIVE","HOMEPATH"})
        {
            var value = Environment.GetEnvironmentVariable(name);
            if (value != null) info.EnvironmentVariables[name] = value;
        }
        info.EnvironmentVariables["PATH"] = Path.Combine(Environment.GetEnvironmentVariable("SYSTEMROOT"), "System32");
        info.EnvironmentVariables["TEMP"] = scratch;
        info.EnvironmentVariables["TMP"] = scratch;
        info.EnvironmentVariables["AWS_CONFIG_FILE"] = Path.Combine(scratch, "absent-aws-config");
        info.EnvironmentVariables["AWS_SHARED_CREDENTIALS_FILE"] = Path.Combine(scratch, "absent-aws-credentials");
        info.EnvironmentVariables["DISABLE_AUTOUPDATER"] = "1";
        info.EnvironmentVariables["DISABLE_TELEMETRY"] = "1";
        info.EnvironmentVariables["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"] = "1";
        using (var process = Process.Start(info))
        {
            if (process == null) throw new IOException("Metadata check could not start.");
            process.StandardInput.Close();
            var stdout = Task.Factory.StartNew(() => Bounded(process.StandardOutput, 262144));
            var stderr = Task.Factory.StartNew(() => Bounded(process.StandardError, 65536));
            if (!process.WaitForExit(timeout))
            {
                try { process.Kill(); process.WaitForExit(2000); } catch (InvalidOperationException) {}
                throw new IOException("Metadata check timed out.");
            }
            if (!Task.WaitAll(new Task[] {stdout, stderr}, 2000) || stdout.Result == null || stderr.Result == null)
                throw new InvalidDataException("Metadata output exceeded the check limit.");
            code = process.ExitCode;
            return stdout.Result; // Only the caller's selected fields are reported. No raw logs.
        }
    }

    static Dictionary<string, object> JsonResult(string output)
    {
        var json = new JavaScriptSerializer { MaxJsonLength = 262144 };
        Dictionary<string,object> result = null;
        foreach (var line in output.Split(new char[] {'\n'}, StringSplitOptions.RemoveEmptyEntries))
        {
            var obj = json.DeserializeObject(line) as Dictionary<string,object>;
            if (obj != null && Value(obj, "type") == "result") result = obj;
        }
        if (result == null) throw new InvalidDataException("Baryframe did not return a metadata result.");
        return result;
    }

    static string Value(Dictionary<string,object> obj, string key)
    {
        object value;
        return obj.TryGetValue(key, out value) && value != null ? value.ToString() : "";
    }

    static Dictionary<string,string> DetectClients(string target, string scratch)
    {
        string data = Output(scratch, "data");
        int code;
        string raw = Metadata(Output(target, "baryframe-cli.exe"),
            "provider list --json --home " + Quoted(target) + " --data " + Quoted(data), scratch, 20000, out code);
        if (code != 0) throw new IOException("Baryframe provider detection failed.");
        var result = JsonResult(raw);
        object value;
        if (!result.TryGetValue("providers", out value)) throw new InvalidDataException("Missing provider list.");
        var rows = value as object[];
        if (rows == null) throw new InvalidDataException("Malformed provider list.");
        var paths = new Dictionary<string,string>();
        foreach (var row in rows)
        {
            var obj = row as Dictionary<string,object>;
            if (obj == null) continue;
            string route = Value(obj, "provider");
            if (route != "claude" && route != "codex") continue;
            string path = Value(obj, "program");
            if (path.Length > 0 && AbsoluteLocal(path) && File.Exists(path))
                paths[route] = Path.GetFullPath(path);
        }
        return paths;
    }

    static bool CheckClients(string target, bool interactive)
    {
        if (!AbsoluteLocal(target)) throw new IOException("Use an absolute local installed app folder.");
        target = Path.GetFullPath(target).TrimEnd('\\');
        NoReparse(target);
        FileHash(Output(target, "baryframe.exe"), DesktopHash);
        FileHash(Output(target, "baryframe-cli.exe"), CliHash);
        string scratch = Output(target, ".bf-client-check-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(scratch);
        try
        {
            var paths = DetectClients(target, scratch);
            var text = new StringBuilder("Existing clients detected by this Baryframe build (default discovery, no overrides):\n");
            foreach (var route in new string[] {"claude", "codex"})
                text.AppendLine(route + ": " + (paths.ContainsKey(route) ? paths[route] : "Not found"));
            text.AppendLine("\nVersion pins: Claude 2.1.354 or 2.1.337; Codex 0.179.0, 0.179.0-alpha.5.1, 0.180.0-alpha.5 or 0.180.0-alpha.5.1 (schema-tested, no live acceptance).");
            text.AppendLine("Only approve probes if you recognize these as your official installed clients. No install, update, sign-in or model request.");
            if (interactive && MessageBox.Show(text.ToString() + "\nRun version and readiness checks?", "Existing provider clients",
                MessageBoxButtons.YesNo, MessageBoxIcon.Question, MessageBoxDefaultButton.Button2) != DialogResult.Yes) return false;
            var summary = new StringBuilder("Existing-client compatibility (no inference):\n");
            bool ready = true;
            foreach (var route in new string[] {"claude", "codex"})
            {
                if (!paths.ContainsKey(route))
                {
                    summary.AppendLine(route + ": not detected; no software installed.");
                    ready = false; continue;
                }
                int code;
                string found = "";
                try
                {
                    string raw = Metadata(paths[route], "--version", scratch, 12000, out code);
                    string[] words = raw.Split((char[])null, StringSplitOptions.RemoveEmptyEntries);
                    string token = words.Length > 0 ? words[0] : "";
                    if (route == "codex" && token == "codex-cli" && words.Length > 1) token = words[1];
                    if (code == 0 && Regex.IsMatch(token, @"^[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.]+)?(?:\+[A-Za-z0-9.]+)?$"))
                        found = token;
                }
                catch (Exception) { /* Report no version rather than exposing provider output. */ }
                bool pinned = route == "claude" ? found == "2.1.337" || found == "2.1.354" :
                    found == "0.179.0" || found == "0.179.0-alpha.5.1" || found == "0.180.0-alpha.5" || found == "0.180.0-alpha.5.1";
                summary.AppendLine(route + ": " + (found.Length > 0 ? found : "version not established") +
                    (pinned ? " (pinned version)" : " (unverified version; no downgrade or override performed)"));
                ready &= pinned;
            }
            // The doctor does not open a Codex thread or send a model prompt.
            try
            {
                int code;
                // Exact Baryframe doctor checks Claude's pinned version and first-party status;
                // Codex check is file-presence only. Other provider credentials are in absent scratch paths.
                string raw = Metadata(Output(target, "baryframe-cli.exe"), "doctor --json --home " +
                    Quoted(target) + " --data " + Quoted(Output(scratch, "data")), scratch, 30000, out code);
                var result = JsonResult(raw);
                object value;
                if (result.TryGetValue("checks", out value) && value is object[])
                    foreach (var row in (object[])value)
                    {
                        var check = row as Dictionary<string,object>;
                        if (check == null) continue;
                        if (Value(check, "check") == "claude")
                        {
                            bool ok = Value(check, "state") == "ok";
                            summary.AppendLine("Claude first-party subscription metadata: " + (ok ? "verified" : "not established"));
                            ready &= ok;
                        }
                        if (Value(check, "check") == "codex")
                        {
                            bool ok = Value(check, "state") == "ok";
                            summary.AppendLine("Codex sign-in file presence only: " +
                                (ok ? "present; session not authenticated by this check" : "not established"));
                            ready &= ok;
                        }
                    }
            }
            catch (Exception)
            {
                summary.AppendLine("Readiness metadata could not be established; no inference attempted.");
                ready = false;
            }
            summary.AppendLine("Version metadata is not executable authenticity or live-provider acceptance. Unsupported versions remain unsupported.");
            summary.AppendLine("For an already installed official compatible alternative, configure its absolute executable path in Baryframe yourself; no override is written.");
            summary.AppendLine("API/Bedrock routes and OpenCode API connections do not need bundled host provider clients. Project CLI tool image is not installed.");
            if (interactive) MessageBox.Show(summary.ToString(), "Existing client compatibility", MessageBoxButtons.OK, MessageBoxIcon.Information);
            else Console.WriteLine(summary.ToString());
            return ready;
        }
        finally
        {
            string resolved = Path.GetFullPath(scratch);
            if (Directory.Exists(resolved) && resolved.StartsWith(target + "\\", StringComparison.OrdinalIgnoreCase) &&
                Path.GetFileName(resolved).StartsWith(".bf-client-check-", StringComparison.Ordinal))
            {
                NoReparse(resolved);
                Directory.Delete(resolved, true);
            }
        }
    }

    [STAThread]
    static int Main(string[] args)
    {
        bool interactive = args.Length == 0;
        try
        {
            string target;
            if (args.Length == 3 && args[0] == "/check-clients" && args[2] == "/confirm-existing-clients")
                return CheckClients(args[1], false) ? 0 : 3;
            if (args.Length == 4 && args[0] == "/runtime" && args[3] == "/confirm-owned-runtime")
            {
                Console.Error.WriteLine("This setup already includes the exact minimal runtime. Install to a new unused folder; runtime replacement is disabled.");
                // Runtime replacement is disabled in this bundled installer.
                return 1;
            }
            if (interactive)
            {
                Application.EnableVisualStyles();
                using (var folder = new FolderBrowserDialog())
                {
                    folder.Description = "Alpha with bundled provider-free VM runtime (no provider clients). Choose a writable local NTFS folder. Setup creates " + Release + " inside it.";
                    folder.SelectedPath = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                    if (folder.ShowDialog() != DialogResult.OK) return 2;
                    target = Path.Combine(folder.SelectedPath, Release);
                }
            }
            else if (args.Length == 2 && args[0] == "/install" && args[1].Length >= 3 &&
                     Char.IsLetter(args[1][0]) && args[1][1] == ':' &&
                     (args[1][2] == '\\' || args[1][2] == '/'))
                target = args[1];
            else return 2;
            Install(target);
            if (interactive)
            {
                MessageBox.Show("Application files verified and installed in:\n" + target +
                    "\n\nThe pinned provider-free VM runtime is included. Windows Hypervisor Platform and OpenSSH prerequisites still apply. Provider clients and Project CLI tool image are NOT included. Read README.md and component-specific license/source notices. No provider sign-in or setup is performed.",
                    "Baryframe installed", MessageBoxButtons.OK, MessageBoxIcon.Information);
                // Bundled runtime was already checksum-verified during installation.
                if (MessageBox.Show("Check the provider clients already installed on this PC? No software is installed or updated. " +
                    "Setup shows the detected paths before any version/readiness probes. No sign-in or model request.",
                    "Optional provider compatibility check", MessageBoxButtons.YesNo, MessageBoxIcon.Question,
                    MessageBoxDefaultButton.Button2) == DialogResult.Yes)
                {
                    try { CheckClients(target, true); }
                    catch (Exception e) { MessageBox.Show("Client check did not complete: " + e.Message,
                        "Existing client compatibility", MessageBoxButtons.OK, MessageBoxIcon.Warning); }
                }
            }
            return 0;
        }
        catch (Exception error)
        {
            if (interactive) MessageBox.Show(error.Message, "Baryframe setup stopped", MessageBoxButtons.OK, MessageBoxIcon.Error);
            else Console.Error.WriteLine(error.Message);
            return 1;
        }
    }
}

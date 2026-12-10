using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

// Windows directory metadata is read in batches. Individual files are never opened.
public sealed class CleanupDiskUsage
{
    private const uint ListDirectory = 1;
    private const uint ShareAll = 7;
    private const uint OpenExisting = 3;
    private const uint DirectoryHandle = 0x02000000;
    private const uint OpenReparsePoint = 0x00200000;
    private const uint OpenNoRecall = 0x00100000;

    private const uint Directory = 0x10;
    private const uint Reparse = 0x400;
    private const uint NameSurrogate = 0x20000000;
    private const uint RequiresRecall = 0x00441000;
    private const uint CloudTag = 0x9000001a;
    private const uint CloudTagMask = 0xffff0fff;

    private const int AttributeTagInfo = 9;
    private const int ExtendedDirectoryInfo = 19;
    private const int ExtendedDirectoryRestartInfo = 20;
    private const int EntryHeaderSize = 88;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFile(
        string path, uint access, uint share, IntPtr security, uint disposition,
        uint flags, IntPtr template);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandleEx(
        SafeFileHandle handle, int infoClass, [Out] byte[] buffer, int size);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetLongPathName(string path, StringBuilder longPath, int capacity);

    private struct FileId : IEquatable<FileId>
    {
        public ulong Low;
        public ulong High;

        public bool Equals(FileId other)
        {
            return Low == other.Low && High == other.High;
        }

        public override int GetHashCode()
        {
            return Low.GetHashCode() ^ High.GetHashCode();
        }
    }

    private sealed class Entry
    {
        public string Name;
        public long Allocated;
        public uint Attributes;
        public uint Tag;
        public FileId Id;

        public bool IsDirectory { get { return (Attributes & Directory) != 0; } }
        public bool IsLink { get { return (Attributes & Reparse) != 0 && (Tag & NameSurrogate) != 0; } }
    }

    private sealed class Row
    {
        public string Name;
        public long Bytes;
        public long Files;
        public long Skipped;
        public long Unreadable;
    }

    private readonly HashSet<FileId> seenFiles = new HashSet<FileId>();
    private readonly byte[] directoryBuffer = new byte[65536];
    private readonly byte[] attributesBuffer = new byte[8];

    private static bool CanList(uint attrs, uint tag)
    {
        return (attrs & Directory) != 0
            && (attrs & RequiresRecall) == 0
            && ((attrs & Reparse) == 0 || (tag & CloudTagMask) == CloudTag);
    }

    private IEnumerable<Entry> List(string path)
    {
        using (SafeFileHandle handle = CreateFile(path, ListDirectory, ShareAll, IntPtr.Zero,
            OpenExisting, DirectoryHandle | OpenReparsePoint | OpenNoRecall, IntPtr.Zero))
        {
            if (handle.IsInvalid)
                throw new Win32Exception();

            if (!GetFileInformationByHandleEx(handle, AttributeTagInfo, attributesBuffer, attributesBuffer.Length))
                throw new Win32Exception();

            if (!CanList(BitConverter.ToUInt32(attributesBuffer, 0), BitConverter.ToUInt32(attributesBuffer, 4)))
                throw new IOException("The directory is a link or requires a cloud download.");

            int infoClass = ExtendedDirectoryRestartInfo;
            while (GetFileInformationByHandleEx(handle, infoClass, directoryBuffer, directoryBuffer.Length))
            {
                infoClass = ExtendedDirectoryInfo;
                int offset = 0;
                while (true)
                {
                    // FILE_ID_EXTD_DIR_INFO layout is identical on 32-bit and 64-bit Windows.
                    int next = BitConverter.ToInt32(directoryBuffer, offset);
                    int nameLength = BitConverter.ToInt32(directoryBuffer, offset + 60);
                    if (nameLength <= 0 || nameLength % 2 != 0 || nameLength > directoryBuffer.Length - offset - EntryHeaderSize)
                        throw new InvalidDataException("Windows returned invalid directory metadata.");

                    string name = Encoding.Unicode.GetString(directoryBuffer, offset + EntryHeaderSize, nameLength);
                    if (name != "." && name != "..")
                    {
                        yield return new Entry {
                            Name = name,
                            Allocated = Math.Max(0, BitConverter.ToInt64(directoryBuffer, offset + 48)),
                            Attributes = BitConverter.ToUInt32(directoryBuffer, offset + 56),
                            Tag = BitConverter.ToUInt32(directoryBuffer, offset + 68),
                            Id = new FileId {
                                Low = BitConverter.ToUInt64(directoryBuffer, offset + 72),
                                High = BitConverter.ToUInt64(directoryBuffer, offset + 80)
                            }
                        };
                    }

                    if (next == 0)
                        break;
                    if (next < EntryHeaderSize + nameLength || next > directoryBuffer.Length - offset - EntryHeaderSize)
                        throw new InvalidDataException("Windows returned an invalid directory entry offset.");
                    offset += next;
                }
            }

            int error = Marshal.GetLastWin32Error();
            if (error != 2 && error != 18)
                throw new Win32Exception(error);
        }
    }

    private static string Join(string path, string name)
    {
        return path.EndsWith("\\", StringComparison.Ordinal) ? path + name : path + "\\" + name;
    }

    private void CountFile(Row row, Entry entry)
    {
        if (entry.IsLink)
        {
            row.Skipped++;
            return;
        }
        if ((entry.Id.Low != 0 || entry.Id.High != 0) && !seenFiles.Add(entry.Id))
            return;
        row.Bytes += entry.Allocated;
        row.Files++;
    }

    private void CountTree(string root, Entry entry, Row row)
    {
        if (!entry.IsDirectory)
        {
            CountFile(row, entry);
            return;
        }
        if (!CanList(entry.Attributes, entry.Tag))
        {
            row.Skipped++;
            return;
        }

        var pending = new Stack<string>();
        pending.Push(Join(root, entry.Name));
        while (pending.Count != 0)
        {
            string path = pending.Pop();
            try
            {
                foreach (Entry child in List(path))
                {
                    if (!child.IsDirectory)
                        CountFile(row, child);
                    else if (CanList(child.Attributes, child.Tag))
                        pending.Push(Join(path, child.Name));
                    else
                        row.Skipped++;
                }
            }
            catch (Win32Exception) { row.Unreadable++; }
            catch (IOException) { row.Unreadable++; }
        }
    }

    private string ResolveDirectory(string root, string path)
    {
        string current = root;
        foreach (string component in path.Substring(3).Split(new[] { '\\' }, StringSplitOptions.RemoveEmptyEntries))
        {
            Entry found = FindEntry(current, component);
            if (found == null)
            {
                // A short 8.3 alias is absent from FILE_ID_EXTD_DIR_INFO.
                var longName = new StringBuilder(32768);
                uint length = GetLongPathName(Join(current, component), longName, longName.Capacity);
                if (length != 0 && length < longName.Capacity)
                {
                    string expanded = longName.ToString();
                    found = FindEntry(current, expanded.Substring(expanded.LastIndexOf('\\') + 1));
                }
            }
            if (found == null || !CanList(found.Attributes, found.Tag))
                throw new IOException("Directory not found, inaccessible, or excluded: " + component);
            current = Join(current, found.Name);
        }
        return current;
    }

    private Entry FindEntry(string parent, string name)
    {
        Entry found = null;
        foreach (Entry entry in List(parent))
        {
            if (entry.Name == name)
                return entry;
            if (string.Equals(entry.Name, name, StringComparison.OrdinalIgnoreCase))
                found = entry;
        }
        return found;
    }

    public static void Scan(string path, string windowsFolder)
    {
        var reader = new CleanupDiskUsage();
        string driveRoot = path.Substring(0, 3);
        var drive = new DriveInfo(driveRoot);
        if (drive.DriveType != DriveType.Fixed || drive.DriveFormat != "NTFS")
            throw new IOException("The disk usage reader requires a local fixed NTFS drive.");

        string root = reader.ResolveDirectory(@"\\?\" + driveRoot, path);
        // Finish enumeration before starting each subtree because the reader reuses its buffer.
        var children = new List<Entry>(reader.List(root));
        children.Sort(delegate(Entry left, Entry right) {
            bool leftIsWindows = string.Equals(left.Name, windowsFolder, StringComparison.OrdinalIgnoreCase);
            bool rightIsWindows = string.Equals(right.Name, windowsFolder, StringComparison.OrdinalIgnoreCase);
            return leftIsWindows == rightIsWindows
                ? StringComparer.OrdinalIgnoreCase.Compare(left.Name, right.Name)
                : (leftIsWindows ? -1 : 1);
        });

        foreach (Entry child in children)
        {
            var row = new Row { Name = child.Name };
            reader.CountTree(root, child, row);
            // Escape the record separators before returning a name to Rust.
            Console.WriteLine("entry\t{0}\t{1}\t{2}\t{3}\t{4}",
                row.Bytes, row.Files, row.Unreadable, row.Skipped,
                row.Name.Replace("\t", "\\t").Replace("\r", "\\r").Replace("\n", "\\n"));
        }
        Console.WriteLine("volume\t{0}\t{1}", drive.TotalSize, drive.TotalFreeSpace);
    }
}

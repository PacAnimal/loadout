# Starts a command in a chosen session of a desktop user, from SYSTEM (gui-smoke.ps1 over ssh runs in
# session 0, which has no visible desktop). It picks the user's Active (connected) session if there is one,
# else their most recently disconnected one, and starts the command there on winsta0\default with the
# user's own token and environment, so its windows open on that desktop.
# It must run outside any job that forbids breakaway (an ssh endpoint's), which Windows will not let start a
# process in another session; gui-smoke.ps1 runs it as a one-off SYSTEM scheduled task for that.
#   powershell.exe -File launch.ps1 <user> <command line> <working dir> [<out file>]
# Prints two lines: `session <id> <state>` (state Active or Disconnected) and `pid <n>` of the process, or
# `error <message>` and exits 1; to <out file> when given (a scheduled task has no stdout).
param([string]$User, [string]$CommandLine, [string]$WorkDir, [string]$OutFile)
$ErrorActionPreference = 'Stop'

# a failure anywhere, compiling the helper too, is reported as `error …` (to <out file> when given)
$lines = try {
Add-Type @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class LoadoutLaunch {
	[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
	struct WTS_SESSION_INFO { public int SessionId; public IntPtr WinStationName; public int State; }

	[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
	struct STARTUPINFO {
		public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
		public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
		public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
	}

	[StructLayout(LayoutKind.Sequential)]
	struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }

	[DllImport("wtsapi32.dll", SetLastError = true)]
	static extern bool WTSEnumerateSessions(IntPtr server, int reserved, int version, out IntPtr info, out int count);
	[DllImport("wtsapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
	static extern bool WTSQuerySessionInformation(IntPtr server, int session, int infoClass, out IntPtr buf,
		out int bytes);
	[DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr p);
	[DllImport("wtsapi32.dll", SetLastError = true)] static extern bool WTSQueryUserToken(int session, out IntPtr token);
	[DllImport("advapi32.dll", SetLastError = true)]
	static extern bool DuplicateTokenEx(IntPtr token, uint access, IntPtr attrs, int level, int type, out IntPtr dup);
	[DllImport("userenv.dll", SetLastError = true)]
	static extern bool CreateEnvironmentBlock(out IntPtr env, IntPtr token, bool inherit);
	[DllImport("userenv.dll", SetLastError = true)] static extern bool DestroyEnvironmentBlock(IntPtr env);
	[DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
	static extern bool CreateProcessAsUser(IntPtr token, string app, string cmd, IntPtr pattrs, IntPtr tattrs,
		bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
	[DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
	[DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
	[DllImport("advapi32.dll", SetLastError = true)]
	static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
	[DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
	static extern bool LookupPrivilegeValue(string system, string name, out long luid);
	[StructLayout(LayoutKind.Sequential, Pack = 4)]
	struct TOKEN_PRIVILEGES { public int Count; public long Luid; public int Attributes; }
	[DllImport("advapi32.dll", SetLastError = true)]
	static extern bool AdjustTokenPrivileges(IntPtr token, bool disableAll, ref TOKEN_PRIVILEGES state, int len,
		IntPtr prev, IntPtr ret);

	// the failing call with its Win32 error number, which the message alone does not show
	static Win32Exception Err(string what) {
		int code = Marshal.GetLastWin32Error();
		return new Win32Exception(code, what + " failed: error " + code + " (" + new Win32Exception(code).Message + ")");
	}

	// SYSTEM holds the privileges CreateProcessAsUser needs, but an ssh endpoint may start it with them
	// disabled; enabling one that is held needs nothing more
	static void Enable(string name) {
		IntPtr token;
		// TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY
		if (!OpenProcessToken(GetCurrentProcess(), 0x20 | 0x8, out token)) throw Err("OpenProcessToken");
		try {
			var tp = new TOKEN_PRIVILEGES { Count = 1, Attributes = 0x2 };  // SE_PRIVILEGE_ENABLED
			if (!LookupPrivilegeValue(null, name, out tp.Luid)) throw Err("LookupPrivilegeValue " + name);
			// AdjustTokenPrivileges succeeds without enabling a privilege the token lacks (ERROR_NOT_ALL_ASSIGNED)
			if (!AdjustTokenPrivileges(token, false, ref tp, 0, IntPtr.Zero, IntPtr.Zero) || Marshal.GetLastWin32Error() != 0)
				throw Err("AdjustTokenPrivileges " + name);
		} finally { CloseHandle(token); }
	}

	const int WTSActive = 0, WTSDisconnected = 4;
	const int WTSUserName = 5, WTSDomainName = 7, WTSSessionInfo = 24;

	static string Text(int session, int cls) {
		IntPtr buf; int n;
		if (!WTSQuerySessionInformation(IntPtr.Zero, session, cls, out buf, out n)) return "";
		try { return Marshal.PtrToStringUni(buf) ?? ""; } finally { WTSFreeMemory(buf); }
	}

	// WTSINFOW's DisconnectTime (a FILETIME), to order disconnected sessions; 0 when unknown
	static long DisconnectTime(int session) {
		IntPtr buf; int n;
		if (!WTSQuerySessionInformation(IntPtr.Zero, session, WTSSessionInfo, out buf, out n)) return 0;
		try {
			// WTSINFOW: State, SessionId, 6 counters (int), WinStationName[32], Domain[17], UserName[21]
			// (WCHAR), then ConnectTime, DisconnectTime, LastInputTime, LogonTime, CurrentTime (LARGE_INTEGER)
			int offset = 4 * 8 + 2 * (32 + 17 + 21);
			offset = (offset + 7) & ~7;
			return Marshal.ReadInt64(buf, offset + 8);
		} finally { WTSFreeMemory(buf); }
	}

	// The session to use for `user` (DOMAIN\name or name): Active first, else the latest Disconnected one
	public static int[] Choose(string user) {
		string want = user.Contains("\\") ? user.Substring(user.LastIndexOf('\\') + 1) : user;
		string wantDomain = user.Contains("\\") ? user.Substring(0, user.LastIndexOf('\\')) : null;
		IntPtr info; int count;
		if (!WTSEnumerateSessions(IntPtr.Zero, 0, 1, out info, out count)) throw new Win32Exception();
		int best = -1, bestState = -1; long bestTime = long.MinValue;
		try {
			int size = Marshal.SizeOf(typeof(WTS_SESSION_INFO));
			for (int i = 0; i < count; i++) {
				var s = (WTS_SESSION_INFO)Marshal.PtrToStructure(new IntPtr(info.ToInt64() + i * size), typeof(WTS_SESSION_INFO));
				if (s.State != WTSActive && s.State != WTSDisconnected) continue;
				if (!string.Equals(Text(s.SessionId, WTSUserName), want, StringComparison.OrdinalIgnoreCase)) continue;
				// a bare short domain (AD) or a dotted one: either side may be the short form
				string dom = Text(s.SessionId, WTSDomainName);
				if (wantDomain != null && !string.Equals(dom, wantDomain, StringComparison.OrdinalIgnoreCase)
					&& !wantDomain.StartsWith(dom + ".", StringComparison.OrdinalIgnoreCase)
					&& !dom.StartsWith(wantDomain + ".", StringComparison.OrdinalIgnoreCase)) continue;
				long t = s.State == WTSActive ? long.MaxValue : DisconnectTime(s.SessionId);
				if (best < 0 || t > bestTime) { best = s.SessionId; bestState = s.State; bestTime = t; }
			}
		} finally { WTSFreeMemory(info); }
		return new[] { best, bestState };
	}

	// Starts `cmd` in `session` as its user on winsta0\default, its window hidden; returns the pid
	public static int Start(int session, string cmd, string dir) {
		IntPtr token = IntPtr.Zero, primary = IntPtr.Zero, env = IntPtr.Zero;
		Enable("SeAssignPrimaryTokenPrivilege");
		Enable("SeIncreaseQuotaPrivilege");
		try {
			if (!WTSQueryUserToken(session, out token)) throw Err("WTSQueryUserToken");
			// MAXIMUM_ALLOWED, SecurityImpersonation, TokenPrimary
			if (!DuplicateTokenEx(token, 0x02000000, IntPtr.Zero, 2, 1, out primary))
				throw Err("DuplicateTokenEx");
			if (!CreateEnvironmentBlock(out env, primary, false))
				throw Err("CreateEnvironmentBlock");
			var si = new STARTUPINFO();
			si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
			si.lpDesktop = "winsta0\\default";
			si.dwFlags = 0x1;       // STARTF_USESHOWWINDOW
			si.wShowWindow = 0;     // SW_HIDE: the console of run.cmd; loadout's own window shows itself
			PROCESS_INFORMATION pi;
			// CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_CONSOLE
			if (!CreateProcessAsUser(primary, null, cmd, IntPtr.Zero, IntPtr.Zero, false, 0x400 | 0x10, env, dir, ref si,
					out pi))
				throw Err("CreateProcessAsUser");
			CloseHandle(pi.hThread);
			CloseHandle(pi.hProcess);
			return pi.dwProcessId;
		} finally {
			if (env != IntPtr.Zero) DestroyEnvironmentBlock(env);
			if (primary != IntPtr.Zero) CloseHandle(primary);
			if (token != IntPtr.Zero) CloseHandle(token);
		}
	}
}
'@

	$chosen = [LoadoutLaunch]::Choose($User)
	if ($chosen[0] -lt 0) { throw "'$User' has no Active or Disconnected session on this box" }
	$state = if ($chosen[1] -eq 0) { 'Active' } else { 'Disconnected' }
	"session $($chosen[0]) $state"
	"pid $([LoadoutLaunch]::Start($chosen[0], $CommandLine, $WorkDir))"
	$rc = 0
} catch {
	"error $($_.Exception.Message)"
	$rc = 1
}
if ($OutFile) { Set-Content -LiteralPath $OutFile -Value $lines } else { $lines }
exit $rc

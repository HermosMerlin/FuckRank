' Silent startup for fuckRank (Rust) - no console window.
' Double-click to run in background.

Set WshShell = WScript.CreateObject("WScript.Shell")
Set FSO = CreateObject("Scripting.FileSystemObject")

Dim ProjectDir, ExePath
ProjectDir = FSO.GetParentFolderName(WScript.ScriptFullName)
WshShell.CurrentDirectory = ProjectDir

ExePath = ProjectDir & "\target\release\fuckRank.exe"
If Not FSO.FileExists(ExePath) Then
    WshShell.Run "cmd /c build.bat", 0, True
End If

If Not FSO.FileExists(ExePath) Then
    MsgBox "fuckRank.exe not found. Build failed; run build.bat manually.", 16, "fuckRank"
Else
    WshShell.Run "cmd /c """ & ExePath & """ 2>> runtime.log", 0, False
End If

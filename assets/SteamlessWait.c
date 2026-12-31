// Steamless Coop R3. Linux Wine/Proton launcher and child lifetime monitor.
// Build: zig cc -target x86_64-windows-gnu -Os -s -Wl,--subsystem,windows SteamlessWait.c -o SteamlessWait.exe
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0601
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <tlhelp32.h>
#include <stdio.h>
#include <wchar.h>
static HANDLE logfile;
static ULONGLONG start;
static WCHAR root[32768], image[32768], expected[32768];
static void event(const char *name,DWORD value) {
    char line[160]; DWORD written;
    int n=snprintf(line,sizeof(line),"%llu ms  %s 0x%08lX\n",(unsigned long long)(GetTickCount64()-start),name,(unsigned long)value);
    if(n>0 && n<(int)sizeof(line)) WriteFile(logfile,line,(DWORD)n,&written,NULL);
}
// Only wait for eldenring.exe from our own game folder. Never stop a process.
static HANDLE find_game(void) {
    HANDLE snap=CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS,0), found=NULL;
    PROCESSENTRY32W item={0};
    item.dwSize=sizeof(item);
    if(snap==INVALID_HANDLE_VALUE) return NULL;
    if(Process32FirstW(snap,&item)) do {
        if(lstrcmpiW(item.szExeFile,L"eldenring.exe")) continue;
        HANDLE p=OpenProcess(SYNCHRONIZE|PROCESS_QUERY_LIMITED_INFORMATION,FALSE,item.th32ProcessID);
        if(!p) continue;
        DWORD len=32768;
        if(QueryFullProcessImageNameW(p,0,image,&len) && !lstrcmpiW(image,expected)){
            found=p;
            break;
        }
        CloseHandle(p);
    } while(Process32NextW(snap,&item));
    CloseHandle(snap);
    return found;
}
static DWORD finish(HANDLE proc,const char *label) {
    DWORD code=0;
    if(WaitForSingleObject(proc,INFINITE)!=WAIT_OBJECT_0 || !GetExitCodeProcess(proc,&code)){
        event("wait failed",GetLastError());
        code=1;
    } else event(label,code);
    CloseHandle(proc);
    return code;
}
int WINAPI WinMain(HINSTANCE a,HINSTANCE b,LPSTR args,int show) {
    (void)a;(void)b;(void)args;(void)show;
    start=GetTickCount64();
    DWORD n=GetModuleFileNameW(NULL,root,32768);
    if(!n || n>=32740) return 2;
    WCHAR *slash=wcsrchr(root,L'\\');
    if(!slash) return 2;
    *slash=0;
    if(!SetCurrentDirectoryW(root)) return 2;
    wcscpy(expected,root);
    wcscat(expected,L"\\eldenring.exe");
    // Exclusive creation avoids overwriting an existing log or following a link.
    logfile=CreateFileW(L"SteamlessWait.log",GENERIC_WRITE,FILE_SHARE_READ,NULL,CREATE_NEW,FILE_ATTRIBUTE_NORMAL,NULL);
    if(logfile==INVALID_HANDLE_VALUE) return 3;
    WCHAR choice[8]={0};
    int compare=GetEnvironmentVariableW(L"SC_R3_COMPARE",choice,8)==1 && choice[0]=='1';
    event(compare?"comparison start":"co-op start",0);
    HANDLE game=find_game();
    if(game) { event("already running",0); CloseHandle(game); return 4; }
    STARTUPINFOW si={0};
    PROCESS_INFORMATION pi={0};
    si.cb=sizeof(si);
    WCHAR mod[]=L"ersc_launcher.exe",plain[]=L"eldenring.exe";
    WCHAR *name=compare?plain:mod;
    wcscat(root,L"\\"); wcscat(root,name);
    if(!CreateProcessW(root,name,NULL,NULL,FALSE,0,NULL,NULL,&si,&pi)){
        event("start failed",GetLastError());return 5;
    }
    CloseHandle(pi.hThread);
    if(compare) return (int)finish(pi.hProcess,"game exit");
    HANDLE launcher=pi.hProcess;
    ULONGLONG deadline=0;
    while(!game) {
        game=find_game();
        if(game) { event("game detected",0); break; }
        if(launcher && WaitForSingleObject(launcher,0)==WAIT_OBJECT_0){
            finish(launcher,"launcher exit");
            launcher=NULL;
            deadline=GetTickCount64()+15000;
        }
        if(!launcher && GetTickCount64()>=deadline){
            event("no matching game observed",0);return 6;
        }
        Sleep(50);
    }
    if(launcher) {
        HANDLE handles[]={launcher,game};
        DWORD result=WaitForMultipleObjects(2,handles,FALSE,INFINITE);
        if(result==WAIT_OBJECT_0) finish(launcher,"launcher exit");
        else CloseHandle(launcher);
    }
    return (int)finish(game,"game exit");
}

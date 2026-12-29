/* Щёлкает по скрытому окну значка вместо мыши: drive.exe post|send <сообщение> <w> <l> */
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
int main(int n, char **a) {
    HWND w = FindWindowA("TorrServerBoostIcon", NULL);
    HWND b = FindWindowA("#32770", NULL);
    if (n < 2) { printf("icon=%d box=%d\n", w != 0, b != 0); return 0; }
    if (!strcmp(a[1], "box")) { char t[600] = ""; HWND s = FindWindowExA(b, NULL, "Static", NULL); while (s) { WCHAR u[600]; GetWindowTextW(s, u, 600); WideCharToMultiByte(CP_UTF8, 0, u, -1, t, 600, 0, 0); if (*t) puts(t); s = FindWindowExA(b, s, "Static", NULL); } return 0; }
    if (!w) return 2;
    UINT m = strtoul(a[2], 0, 0); WPARAM p = strtoul(a[3], 0, 0); LPARAM l = strtoul(a[4], 0, 0);
    if (!strcmp(a[1], "send")) { DWORD_PTR r; SendMessageTimeoutA(w, m, p, l, SMTO_NORMAL, 500, &r); } else PostMessageA(w, m, p, l);
    return 0;
}

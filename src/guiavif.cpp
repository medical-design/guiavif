#include <windows.h>
#include <shellapi.h>
#include <string>
#include <filesystem>
#include <thread>
#include <vector>
#include <deque>
#include <mutex>
#include "resource.h"

namespace fs = std::filesystem;

// --- アプリケーション設定（グローバル変数） ---
float g_TargetScore = 85.0f;
bool g_WebpCompareEnabled = true;
int g_WindowX = CW_USEDEFAULT;
int g_WindowY = CW_USEDEFAULT;

// --- グローバル変数（ログ表示用） ---
HWND g_hWnd = NULL;
HFONT g_hFont = NULL;
std::deque<std::wstring> g_Logs;
std::mutex g_LogMutex;

#define WM_UPDATE_LOG (WM_APP + 1)

// スレッドセーフにログを追加して画面を更新する関数
void AddLog(const std::wstring& msg) {
    std::lock_guard<std::mutex> lock(g_LogMutex);
    g_Logs.push_back(msg);
    if (g_Logs.size() > 18) {
        g_Logs.pop_front();
    }
    if (g_hWnd) {
        PostMessage(g_hWnd, WM_UPDATE_LOG, 0, 0);
    }
}

// --- config.ini の読み書き機構 ---
void LoadOrInitializeConfig() {
    fs::path iniPath = fs::current_path() / L"config.ini";
    std::wstring iniPathStr = iniPath.wstring();

    if (!fs::exists(iniPath)) {
        WritePrivateProfileStringW(L"Settings", L"TargetScore", L"85.0", iniPathStr.c_str());
        WritePrivateProfileStringW(L"Settings", L"WebpCompareEnabled", L"1", iniPathStr.c_str());
        // 初期状態では座標は書き込まない（OSのデフォルトに任せる）
    }

    // スコアとWebP設定の読み込み
    wchar_t scoreBuf[32];
    GetPrivateProfileStringW(L"Settings", L"TargetScore", L"85.0", scoreBuf, 32, iniPathStr.c_str());
    try {
        g_TargetScore = std::stof(scoreBuf);
    } catch (...) {
        g_TargetScore = 85.0f;
    }

    g_WebpCompareEnabled = GetPrivateProfileIntW(L"Settings", L"WebpCompareEnabled", 1, iniPathStr.c_str()) != 0;

    // --- ウィンドウ位置の読み込み（マイナス座標対応のため文字列として取得） ---
    wchar_t xBuf[32], yBuf[32];
    GetPrivateProfileStringW(L"Settings", L"WindowX", L"DEFAULT", xBuf, 32, iniPathStr.c_str());
    GetPrivateProfileStringW(L"Settings", L"WindowY", L"DEFAULT", yBuf, 32, iniPathStr.c_str());

    if (std::wstring(xBuf) != L"DEFAULT" && std::wstring(yBuf) != L"DEFAULT") {
        try {
            g_WindowX = std::stoi(xBuf);
            g_WindowY = std::stoi(yBuf);

            // 【クレバーポイント】画面外（抜かれたモニター等）に配置されないようにチェック
            POINT pt = { g_WindowX, g_WindowY };
            HMONITOR hMon = MonitorFromPoint(pt, MONITOR_DEFAULTTONULL);
            if (hMon == NULL) {
                // その座標にモニターが存在しない場合はデフォルト位置にリセット
                g_WindowX = CW_USEDEFAULT;
                g_WindowY = CW_USEDEFAULT;
            }
        } catch (...) {
            g_WindowX = CW_USEDEFAULT;
            g_WindowY = CW_USEDEFAULT;
        }
    }
}

// --- 外部プロセスを非表示で実行し、標準出力を取得する関数 ---
std::wstring RunCommand(const std::wstring& cmdline, bool captureStdout) {
    SECURITY_ATTRIBUTES sa = { sizeof(SECURITY_ATTRIBUTES), NULL, TRUE };
    HANDLE hRead = NULL, hWrite = NULL;

    if (captureStdout) {
        CreatePipe(&hRead, &hWrite, &sa, 0);
        SetHandleInformation(hRead, HANDLE_FLAG_INHERIT, 0);
    }

    STARTUPINFOW si;
    ZeroMemory(&si, sizeof(si));
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESHOWWINDOW;
    si.wShowWindow = SW_HIDE;

    if (captureStdout) {
        si.dwFlags |= STARTF_USESTDHANDLES;
        si.hStdOutput = hWrite;
        si.hStdError = hWrite;
    }

    PROCESS_INFORMATION pi;
    ZeroMemory(&pi, sizeof(pi));
    std::wstring cmd = cmdline;

    if (CreateProcessW(NULL, &cmd[0], NULL, NULL, captureStdout ? TRUE : FALSE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi)) {
        WaitForSingleObject(pi.hProcess, INFINITE);
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }

    if (captureStdout && hWrite) CloseHandle(hWrite);

    std::wstring result = L"";
    if (captureStdout && hRead) {
        char buffer[256];
        DWORD bytesRead;
        while (ReadFile(hRead, buffer, sizeof(buffer) - 1, &bytesRead, NULL) && bytesRead > 0) {
            buffer[bytesRead] = '\0';
            int wlen = MultiByteToWideChar(CP_UTF8, 0, buffer, -1, NULL, 0);
            wchar_t* wbuf = new wchar_t[wlen];
            MultiByteToWideChar(CP_UTF8, 0, buffer, -1, wbuf, wlen);
            result += wbuf;
            delete[] wbuf;
        }
        CloseHandle(hRead);
    }
    return result;
}

// --- 画像処理パイプライン ---
void ProcessImageTask(std::wstring filePath) {
    fs::path inputPath(filePath);
    std::wstring ext = inputPath.extension().wstring();

    if (ext != L".png" && ext != L".PNG" &&
        ext != L".jpg" && ext != L".JPG" &&
        ext != L".jpeg" && ext != L".JPEG") {
        AddLog(L"Skip: " + inputPath.filename().wstring() + L" is unsupported");
        return;
    }

    fs::path currentDir = inputPath.parent_path();
    std::wstring baseName = inputPath.stem().wstring();

    fs::path tempDir = fs::temp_directory_path();
    DWORD tick = GetTickCount();

    fs::path tempAvif = tempDir / (baseName + L"_" + std::to_wstring(tick) + L".avif");
    fs::path tempPng = tempDir / (baseName + L"_" + std::to_wstring(tick) + L"_eval.png");
    fs::path tempWebp = tempDir / (baseName + L"_" + std::to_wstring(tick) + L".webp");

    fs::path finalAvif = currentDir / (baseName + L".avif");
    fs::path finalWebp = currentDir / (baseName + L".webp");

    AddLog(L"--- Start: " + inputPath.filename().wstring() + L" ---");

    uintmax_t webpSize = 0;
    if (g_WebpCompareEnabled) {
        AddLog(L"Creating WebP Lossless for comparison...");
        std::wstring webpCmd = L"webp/cwebp.exe -lossless -quiet \"" + inputPath.wstring() + L"\" -o \"" + tempWebp.wstring() + L"\"";
        RunCommand(webpCmd, false);

        if (fs::exists(tempWebp)) {
            try {
                webpSize = fs::file_size(tempWebp);
                AddLog(L"-> WebP Lossless size: " + std::to_wstring(webpSize / 1024) + L" KB");
            } catch (...) {}
        }
    }

    int bestValidQ = 101;

    auto evaluateQ = [&](int testQ) -> float {
        if (testQ < 0) testQ = 0;
        if (testQ > 100) testQ = 100;

        std::wstring yuvParam = L"444";
        if (ext == L".jpg" || ext == L".JPG" || ext == L".jpeg" || ext == L".JPEG") {
            yuvParam = L"420";
        }

        std::wstring encCmd = L"avif/avifenc.exe -j 8 -s 3 -q " + std::to_wstring(testQ) +
                              L" -y " + yuvParam + L" \"" + inputPath.wstring() + L"\" \"" + tempAvif.wstring() + L"\"";
        RunCommand(encCmd, false);

        std::wstring decCmd = L"avif/avifdec.exe \"" + tempAvif.wstring() + L"\" \"" + tempPng.wstring() + L"\"";
        RunCommand(decCmd, false);

        std::wstring evalCmd = L"as2c/as2c.exe \"" + inputPath.wstring() + L"\" \"" + tempPng.wstring() + L"\"";
        std::wstring scoreStr = RunCommand(evalCmd, true);

        float s = 0.0f;
        try { s = std::stof(scoreStr); } catch (...) {}

        wchar_t scoreBuf[32];
        swprintf_s(scoreBuf, L"%.2f", s);
        AddLog(L"Testing Quality: " + std::to_wstring(testQ) + L" -> Score: " + std::wstring(scoreBuf));

        if (s >= g_TargetScore && testQ < bestValidQ) {
            bestValidQ = testQ;
        }

        if (fs::exists(tempPng)) fs::remove(tempPng);
        return s;
    };

    // --- AVIF 品質探索アルゴリズム ---
    int q = 68;
    float score = evaluateQ(q);

    if (score >= 99.99f) {
        AddLog(L"Perfect score detected. Search terminated.");
    }
    else if (score < g_TargetScore) {
        while (score < g_TargetScore && q < 100) {
            q += 8;
            if (q > 100) q = 100;
            score = evaluateQ(q);
            if (score >= 99.99f) break;
        }

        if (q == 100 && score < g_TargetScore) {
            AddLog(L"Max quality reached but target not met. Stop search.");
        }
        else if (score < 99.99f) {
            q -= 4; score = evaluateQ(q);
            if (score < g_TargetScore) q += 2; else q -= 2; score = evaluateQ(q);
            if (score < g_TargetScore) q += 1; else q -= 1; score = evaluateQ(q);
        }
    } else {
        while (score >= g_TargetScore && q > 0) {
            q -= 8;
            if (q < 0) q = 0;
            score = evaluateQ(q);
        }
        q += 4; score = evaluateQ(q);
        if (score < g_TargetScore) q += 2; else q -= 2; score = evaluateQ(q);
        if (score < g_TargetScore) q += 1; else q -= 1; score = evaluateQ(q);
    }

    if (bestValidQ == 101) bestValidQ = 100;

    if (q != bestValidQ) {
        AddLog(L"Apply best Quality: " + std::to_wstring(bestValidQ) + L"...");
        q = bestValidQ;
        evaluateQ(q);
    }

    AddLog(L"AVIF Final Quality " + std::to_wstring(q) + L" generated.");

    // --- 最終サイズの比較と決定フェーズ ---
    uintmax_t avifSize = 0;
    if (fs::exists(tempAvif)) {
        try { avifSize = fs::file_size(tempAvif); } catch (...) {}
    }

    bool useWebp = false;
    if (g_WebpCompareEnabled && webpSize > 0 && avifSize > 0) {
        if (avifSize > webpSize) {
            useWebp = true;
            AddLog(L"[WIN] WebP Lossless is smaller! (" + std::to_wstring(avifSize / 1024) + L"KB vs " + std::to_wstring(webpSize / 1024) + L"KB)");
        } else {
            AddLog(L"[WIN] AVIF is smaller! (" + std::to_wstring(avifSize / 1024) + L"KB vs " + std::to_wstring(webpSize / 1024) + L"KB)");
        }
    }

    if (useWebp) {
        if (fs::exists(finalWebp)) fs::remove(finalWebp);
        fs::rename(tempWebp, finalWebp);
        if (fs::exists(tempAvif)) fs::remove(tempAvif);
        AddLog(L"Done: " + finalWebp.filename().wstring());
    } else {
        if (fs::exists(finalAvif)) fs::remove(finalAvif);
        if (fs::exists(tempAvif)) fs::rename(tempAvif, finalAvif);
        if (fs::exists(tempWebp)) fs::remove(tempWebp);
        AddLog(L"Done: " + finalAvif.filename().wstring());
    }

    MessageBeep(MB_OK);
}

// --- ウィンドウプロシージャ（UI制御） ---
LRESULT CALLBACK WndProc(HWND hWnd, UINT message, WPARAM wParam, LPARAM lParam) {
    switch (message) {
    case WM_DROPFILES: {
        HDROP hDrop = (HDROP)wParam;
        UINT fileCount = DragQueryFileW(hDrop, 0xFFFFFFFF, NULL, 0);
        for (UINT i = 0; i < fileCount; i++) {
            wchar_t filePath[MAX_PATH];
            if (DragQueryFileW(hDrop, i, filePath, MAX_PATH)) {
                std::thread(ProcessImageTask, std::wstring(filePath)).detach();
            }
        }
        DragFinish(hDrop);
        break;
    }
    case WM_NCHITTEST: {
        LRESULT hit = DefWindowProc(hWnd, message, wParam, lParam);
        if (hit == HTCLIENT) return HTCAPTION;
        return hit;
    }
    case WM_NCRBUTTONUP: {
        if (wParam == HTCAPTION) DestroyWindow(hWnd);
        break;
    }
    case WM_UPDATE_LOG: {
        InvalidateRect(hWnd, NULL, TRUE);
        break;
    }
    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC hdc = BeginPaint(hWnd, &ps);
        RECT rect;
        GetClientRect(hWnd, &rect);

        HBRUSH hBrush = CreateSolidBrush(RGB(30, 30, 30));
        FillRect(hdc, &rect, hBrush);
        DeleteObject(hBrush);

        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, RGB(220, 220, 220));
        SelectObject(hdc, g_hFont);

        rect.top += 10; rect.bottom -= 10;
        rect.left += 10; rect.right -= 10;

        std::wstring fullLog;
        {
            std::lock_guard<std::mutex> lock(g_LogMutex);
            for (const auto& s : g_Logs) fullLog += s + L"\n";
        }
        DrawTextW(hdc, fullLog.c_str(), -1, &rect, DT_LEFT | DT_TOP | DT_WORDBREAK);

        EndPaint(hWnd, &ps);
        break;
    }
    case WM_DESTROY: {
        // --- 終了時に現在のウィンドウ位置を取得して保存 ---
        RECT rect;
        if (GetWindowRect(hWnd, &rect)) {
            fs::path iniPath = fs::current_path() / L"config.ini";
            std::wstring iniPathStr = iniPath.wstring();
            WritePrivateProfileStringW(L"Settings", L"WindowX", std::to_wstring(rect.left).c_str(), iniPathStr.c_str());
            WritePrivateProfileStringW(L"Settings", L"WindowY", std::to_wstring(rect.top).c_str(), iniPathStr.c_str());
        }
        PostQuitMessage(0);
        break;
    }
    default:
        return DefWindowProcW(hWnd, message, wParam, lParam);
    }
    return 0;
}

// --- メイン関数 ---
int APIENTRY wWinMain(HINSTANCE hInstance, HINSTANCE, LPWSTR, int nCmdShow) {
    LoadOrInitializeConfig();

    const wchar_t CLASS_NAME[] = L"AvifDropWindow";

    WNDCLASSW wc = { 0 };
    wc.lpfnWndProc = WndProc;
    wc.hInstance = hInstance;
    wc.lpszClassName = CLASS_NAME;
    wc.hCursor = LoadCursor(NULL, IDC_ARROW);

    wc.hIcon = LoadIconW(hInstance, MAKEINTRESOURCEW(IDI_APP_ICON));

    RegisterClassW(&wc);

    g_hFont = CreateFontW(-14, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                          OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                          DEFAULT_PITCH | FF_SWISS, L"Arial");

    // 読み込んだ座標（g_WindowX, g_WindowY）を適用してウィンドウを作成
    g_hWnd = CreateWindowExW(
        WS_EX_ACCEPTFILES | WS_EX_TOPMOST,
        CLASS_NAME, L"AVIF Maker",
        WS_POPUP | WS_BORDER,
        g_WindowX, g_WindowY, 320, 320,
        NULL, NULL, hInstance, NULL
    );

    if (g_hWnd == NULL) return 0;

    AddLog(L"Pipeline Ready.");
    wchar_t configLog[128];
    swprintf_s(configLog, L"Config: TGT=%.1f, WebP=%s", g_TargetScore, g_WebpCompareEnabled ? L"ON" : L"OFF");
    AddLog(configLog);
    AddLog(L"- Drop PNG/JPG here");
    AddLog(L"- Right-click to EXIT");

    ShowWindow(g_hWnd, nCmdShow);
    UpdateWindow(g_hWnd);

    MSG msg = { 0 };
    while (GetMessage(&msg, NULL, 0, 0)) {
        TranslateMessage(&msg);
        DispatchMessage(&msg);
    }

    if (g_hFont) DeleteObject(g_hFont);
    return (int)msg.wParam;
}
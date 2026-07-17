rc.exe /fo ..\build\resource.res resource.rc

cl.exe /O2 /EHsc /utf-8 /std:c++17 guiavif.cpp ^
  /Fe:..\guiavif.exe ^
  /Fo:..\build\ ^
  /Fd:..\build\ ^
  /link /SUBSYSTEM:WINDOWS ..\build\resource.res User32.lib Shell32.lib Gdi32.lib
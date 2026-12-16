cmake_minimum_required(VERSION 3.16)

project(NestRead VERSION 0.2.0 LANGUAGES C CXX)
set(CMAKE_AUTOUIC ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_STANDARD 17)

find_package(Qt6 6.5 REQUIRED COMPONENTS Core CorePrivate Quick Xml Network HttpServer Concurrent)
qt_standard_project_setup(REQUIRES 6.5)

# QML files are loaded from res.qrc (qrc:/qml/...). No qt_add_qml_module():
# registering the same files twice only bloated the binary.
# WebAssembly has no system fonts (Qt ships only DejaVu), so bundle a CJK
# fallback font for that target only; desktop/mobile use their system fonts.
set(NESTREAD_EXTRA_RESOURCES "")
if(CMAKE_SYSTEM_NAME STREQUAL "Emscripten")
    list(APPEND NESTREAD_EXTRA_RESOURCES fonts/fonts.qrc)
endif()

qt_add_executable(appnestread
    main.cpp epubreader.hpp epubreader.cpp
    res.qrc
    ${NESTREAD_EXTRA_RESOURCES}
)

set_target_properties(appnestread PROPERTIES
    WIN32_EXECUTABLE TRUE
    MACOSX_BUNDLE TRUE
)

target_link_libraries(appnestread
    PRIVATE Qt6::CorePrivate Qt6::Quick Qt6::Xml Qt6::Network Qt6::HttpServer Qt6::Concurrent
)

if(CMAKE_SYSTEM_NAME STREQUAL "Emscripten")
    # Reading a picked file (weblocalfile: Blob) blocks the calling thread
    # on a JS promise. That needs JSPI or Asyncify 1; the wasm_multithread
    # kit ships with wasm-jspi disabled, so enable Asyncify 1 here (works
    # in every browser, unlike JSPI). -Os follows Qt's own helper: Asyncify
    # instrumentation of unoptimized Debug code can otherwise exceed
    # wasm's per-function local limits.
    target_link_options(appnestread PRIVATE "SHELL:-s ASYNCIFY" "-Os")
endif()

if(ANDROID)
    # Pin the deployment so CLI builds (see README) are reproducible and do
    # not drift with whatever SDK platforms happen to be installed: the
    # machine this was verified on has android-37 installed, which would
    # otherwise silently become compile/target SDK 37.
    math(EXPR NESTREAD_ANDROID_VERSION_CODE
         "${PROJECT_VERSION_MAJOR} * 10000 + ${PROJECT_VERSION_MINOR} * 100 + ${PROJECT_VERSION_PATCH}")
    set_target_properties(appnestread PROPERTIES
        QT_ANDROID_PACKAGE_NAME "com.nestwhile.nestread"
        QT_ANDROID_APP_NAME "NestRead"
        QT_ANDROID_APP_ICON "@mipmap/ic_launcher"
        QT_ANDROID_PACKAGE_SOURCE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/android"
        QT_ANDROID_MIN_SDK_VERSION 28
        QT_ANDROID_COMPILE_SDK_VERSION 36
        QT_ANDROID_TARGET_SDK_VERSION 36
        QT_ANDROID_SDK_BUILD_TOOLS_REVISION "36.0.0"
        QT_ANDROID_VERSION_CODE ${NESTREAD_ANDROID_VERSION_CODE}
        QT_ANDROID_VERSION_NAME "${PROJECT_VERSION}"
        # Books are opened through the system picker (SAF grants), never by
        # scanning shared storage directly, so no storage permission is
        # requested from the OS. (Qt's property format is the internal
        # "name;<permission>" entry; Qt modules still add their own
        # default WRITE_EXTERNAL_STORAGE, which is a no-op on Android 10+.)
        QT_ANDROID_PERMISSIONS "name\\;android.permission.INTERNET"
    )
    qt_android_generate_deployment_settings(appnestread)
    install(TARGETS appnestread DESTINATION .)
endif()

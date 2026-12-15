cmake_minimum_required(VERSION 3.16)

project(og VERSION 0.2.0 LANGUAGES C CXX)
set(CMAKE_AUTOUIC ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_STANDARD 17)

find_package(Qt6 6.5 REQUIRED COMPONENTS Core CorePrivate Quick Xml Network HttpServer Concurrent)
qt_standard_project_setup(REQUIRES 6.5)

# QML files are loaded from res.qrc (qrc:/qml/...). No qt_add_qml_module():
# registering the same files twice only bloated the binary.
qt_add_executable(appog
    main.cpp epubreader.hpp epubreader.cpp
    res.qrc
)

set_target_properties(appog PROPERTIES
    WIN32_EXECUTABLE TRUE
    MACOSX_BUNDLE TRUE
)

target_link_libraries(appog
    PRIVATE Qt6::CorePrivate Qt6::Quick Qt6::Xml Qt6::Network Qt6::HttpServer Qt6::Concurrent
)

if(ANDROID)
    qt_android_generate_deployment_settings(appog)
    install(TARGETS appog DESTINATION .)
endif()

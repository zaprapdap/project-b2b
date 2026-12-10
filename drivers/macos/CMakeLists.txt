cmake_minimum_required(VERSION 3.20)
project(B2BMasterDriver LANGUAGES C)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)

if(APPLE)
    # Build Universal Binary (Apple Silicon arm64 + Intel x86_64)
    if(NOT CMAKE_OSX_ARCHITECTURES)
        set(CMAKE_OSX_ARCHITECTURES "arm64;x86_64")
    endif()
    set(CMAKE_OSX_DEPLOYMENT_TARGET "12.0")

    add_library(B2BMaster MODULE src/b2b_master_plugin.c)
    target_include_directories(B2BMaster PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../shared")
    target_compile_options(B2BMaster PRIVATE -Wall -Wextra -O2)

    set_target_properties(B2BMaster PROPERTIES
        BUNDLE TRUE
        BUNDLE_EXTENSION "driver"
        MACOSX_BUNDLE_INFO_PLIST "${CMAKE_CURRENT_SOURCE_DIR}/Info.plist"
        OUTPUT_NAME "B2BMaster"
    )

    find_library(COREAUDIO_FRAMEWORK CoreAudio REQUIRED)
    find_library(COREFOUNDATION_FRAMEWORK CoreFoundation REQUIRED)
    target_link_libraries(B2BMaster PRIVATE ${COREAUDIO_FRAMEWORK} ${COREFOUNDATION_FRAMEWORK})
else()
    message(STATUS "B2BMaster Core Audio HAL plugin requires macOS SDK; skipping bundle target on ${CMAKE_SYSTEM_NAME}")
endif()

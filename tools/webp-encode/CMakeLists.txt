cmake_minimum_required(VERSION 3.20)
project(stasis_webp_encode C)

include(FetchContent)
foreach(_stasis_webp_option IN ITEMS
        WEBP_BUILD_ANIM_UTILS WEBP_BUILD_CWEBP WEBP_BUILD_DWEBP
        WEBP_BUILD_GIF2WEBP WEBP_BUILD_IMG2WEBP WEBP_BUILD_VWEBP
        WEBP_BUILD_WEBPINFO WEBP_BUILD_LIBWEBPMUX WEBP_BUILD_WEBPMUX
        WEBP_BUILD_EXTRAS WEBP_BUILD_WEBP_JS WEBP_BUILD_FUZZTEST
        WEBP_USE_THREAD)
    set(${_stasis_webp_option} OFF CACHE BOOL "" FORCE)
endforeach()
set(CMAKE_POLICY_DEFAULT_CMP0077 NEW)
set(CMAKE_POLICY_DEFAULT_CMP0091 NEW)
if(POLICY CMP0135)
    cmake_policy(SET CMP0135 NEW)
endif()
# The short dependency name keeps build paths under MSBuild's 260-character limit.
FetchContent_Declare(
    w
    URL https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-1.6.0.tar.gz
    URL_HASH SHA256=e4ab7009bf0629fd11982d4c2aa83964cf244cffba7347ecd39019a9e38c4564
)
set(BUILD_SHARED_LIBS OFF)
FetchContent_MakeAvailable(w)
FetchContent_GetProperties(w SOURCE_DIR libwebp_source)

add_executable(stasis_webp_encode stasis_webp_encode.c)
# The webp target holds the encoder and decoder; it links sharpyuv itself.
target_link_libraries(stasis_webp_encode PRIVATE webp)
target_include_directories(stasis_webp_encode PRIVATE "${libwebp_source}/src")
if(MSVC)
    target_compile_definitions(stasis_webp_encode PRIVATE _CRT_SECURE_NO_WARNINGS)
endif()

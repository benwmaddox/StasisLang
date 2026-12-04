# Optional raster decoders (PNG is always built into SDL_image).
#
#   STASIS_IMAGE_DECODERS  formats a static final build links, e.g. "jpg;webp".
#                          Empty (the default) adds no decoder code.
#
# The shared toolchain runtime never links them: it builds each decoder as a
# library beside itself and loads it on first use. Release kits build the static
# libraries so final builds can link them without sources.

set(STASIS_IMAGE_DECODERS "" CACHE STRING
    "Optional raster decoders linked into the final build: jpg, webp")
set(_stasis_image_dir "${CMAKE_CURRENT_LIST_DIR}")

foreach(_stasis_format IN LISTS STASIS_IMAGE_DECODERS)
    if(NOT _stasis_format MATCHES "^(jpg|webp)$")
        message(FATAL_ERROR "Unknown STASIS_IMAGE_DECODERS entry: ${_stasis_format}")
    endif()
endforeach()

macro(stasis_declare_libwebp)
    if(NOT TARGET webpdecode)
        include(FetchContent)
        if(DEFINED ENV{STASIS_LIBWEBP_SOURCE} AND NOT "$ENV{STASIS_LIBWEBP_SOURCE}" STREQUAL "")
            set(FETCHCONTENT_SOURCE_DIR_STASIS_LIBWEBP "$ENV{STASIS_LIBWEBP_SOURCE}")
        endif()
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
        # DOWNLOAD_EXTRACT_TIMESTAMP is not accepted by the Android CMake 3.22.
        if(POLICY CMP0135)
            cmake_policy(SET CMP0135 NEW)
        endif()
        FetchContent_Declare(
            stasis_libwebp
            URL https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-1.6.0.tar.gz
            URL_HASH SHA256=e4ab7009bf0629fd11982d4c2aa83964cf244cffba7347ecd39019a9e38c4564
        )
        set(_stasis_saved_shared "${BUILD_SHARED_LIBS}")
        set(BUILD_SHARED_LIBS OFF)
        FetchContent_MakeAvailable(stasis_libwebp)
        set(BUILD_SHARED_LIBS "${_stasis_saved_shared}")
        # Only the decode objects are used; keep the rest out of default builds.
        foreach(_stasis_webp_target IN ITEMS webp webpdecoder webpdemux sharpyuv)
            if(TARGET ${_stasis_webp_target})
                set_target_properties(${_stasis_webp_target} PROPERTIES EXCLUDE_FROM_ALL TRUE)
            endif()
        endforeach()
    endif()
endmacro()

function(_stasis_configure_image_decoder target format)
    target_include_directories(${target} PRIVATE "${_stasis_image_dir}")
    set_target_properties(${target} PROPERTIES POSITION_INDEPENDENT_CODE ON)
    if(format STREQUAL "webp")
        FetchContent_GetProperties(stasis_libwebp SOURCE_DIR libwebp_source)
        target_include_directories(${target} PRIVATE "${libwebp_source}/src")
    endif()
    if(MSVC)
        target_compile_definitions(${target} PRIVATE _CRT_SECURE_NO_WARNINGS)
    endif()
endfunction()

function(_stasis_image_decoder_sources out format)
    set(sources "${_stasis_image_dir}/stasis_image_${format}.c")
    if(format STREQUAL "webp")
        list(APPEND sources
            $<TARGET_OBJECTS:webpdecode>
            $<TARGET_OBJECTS:webpdspdecode>
            $<TARGET_OBJECTS:webputilsdecode>)
    endif()
    set(${out} "${sources}" PARENT_SCOPE)
endfunction()

# stasis_image_<format>: static decoder for final builds and release kits.
function(stasis_add_static_image_decoder format)
    if(TARGET stasis_image_${format})
        return()
    endif()
    if(format STREQUAL "webp")
        stasis_declare_libwebp()
    endif()
    _stasis_image_decoder_sources(sources ${format})
    add_library(stasis_image_${format} STATIC ${sources})
    _stasis_configure_image_decoder(stasis_image_${format} ${format})
    if(NOT WIN32)
        target_link_libraries(stasis_image_${format} PUBLIC m)
    endif()
endfunction()

# stasis_image_<format>_plugin: loadable decoder placed beside the shared runtime.
function(stasis_add_image_decoder_plugin format runtime_target)
    if(format STREQUAL "webp")
        stasis_declare_libwebp()
    endif()
    set(target stasis_image_${format}_plugin)
    _stasis_image_decoder_sources(sources ${format})
    add_library(${target} SHARED ${sources})
    _stasis_configure_image_decoder(${target} ${format})
    target_compile_definitions(${target} PRIVATE STASIS_IMAGE_PLUGIN=1)
    if(NOT WIN32)
        target_link_libraries(${target} PRIVATE m)
    endif()
    set_target_properties(${target} PROPERTIES
        OUTPUT_NAME stasis_image_${format}
        # The import library must not share the static decoder's file name:
        # release export finds prebuilt libraries by name.
        ARCHIVE_OUTPUT_NAME stasis_image_${format}_plugin
        C_VISIBILITY_PRESET hidden
        RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
        LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
        ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/image_plugins"
    )
    add_dependencies(${runtime_target} ${target})
    install(TARGETS ${target} RUNTIME DESTINATION bin LIBRARY DESTINATION lib)
endfunction()

# Links the requested decoders into a final executable or app library whose host
# source registers them under STASIS_LINK_IMAGE_<FORMAT>.
function(stasis_link_image_decoders target)
    foreach(format IN LISTS STASIS_IMAGE_DECODERS)
        string(TOUPPER ${format} upper)
        target_compile_definitions(${target} PRIVATE STASIS_LINK_IMAGE_${upper}=1)
        target_link_libraries(${target} PRIVATE stasis_image_${format})
    endforeach()
endfunction()

cmake_minimum_required(VERSION 3.16)
project(stasis_graphics C CXX)
if(IOS)
    enable_language(OBJC)
endif()

include("${CMAKE_CURRENT_SOURCE_DIR}/stasis_desktop_adapter_links.cmake")
include("${CMAKE_CURRENT_SOURCE_DIR}/stasis_image_decoders.cmake")

# Prefer static CRT when possible (for single-exe bundling).
if(MSVC)
    set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
endif()

set(STASIS_RELEASE_ID "development" CACHE STRING "Immutable Stasis toolchain release identity")
set(STASIS_BUILD_FINGERPRINT "" CACHE STRING "Exact source/toolchain fingerprint shared with the CLI")

set(STASIS_MOBILE_PLATFORM OFF)
if(ANDROID OR CMAKE_SYSTEM_NAME STREQUAL "iOS")
    set(STASIS_MOBILE_PLATFORM ON)
endif()

set(STASIS_DESKTOP_TARGET_DEFAULT ON)
if(STASIS_MOBILE_PLATFORM)
    set(STASIS_DESKTOP_TARGET_DEFAULT OFF)
endif()

option(
    STASIS_GRAPHICS_BUILD_SHARED
    "Build the graphics runtime as a DLL"
    ${STASIS_DESKTOP_TARGET_DEFAULT}
)
option(
    STASIS_GRAPHICS_BUILD_STATIC
    "Build the desktop graphics static library"
    ${STASIS_DESKTOP_TARGET_DEFAULT}
)
option(
    STASIS_GRAPHICS_BUNDLE_SDL
    "Build pinned SDL3 and SDL3_image into the graphics runtime"
    OFF
)
option(STASIS_BUILD_RUNNER "Build the stasis DLL runner executable" ${STASIS_DESKTOP_TARGET_DEFAULT})
option(STASIS_BUILD_SYS "Removed sys runtime; accepted and ignored so existing configure commands keep working" OFF)
option(STASIS_BUILD_MONOLITH "Build one direct-bound production AOT executable" OFF)
set(STASIS_MONOLITH_AOT_DIR "" CACHE PATH "Generated direct-bound AOT bundle")
set(STASIS_MONOLITH_MAIN_SOURCE "" CACHE FILEPATH "Generated production host source")
set(STASIS_MONOLITH_OUTPUT_DIR "" CACHE PATH "Production executable output directory")
set(STASIS_MONOLITH_OUTPUT_NAME "stasis_game" CACHE STRING "Production executable file name")
set(STASIS_MONOLITH_NETWORK_LIBRARY "" CACHE FILEPATH "stasis_network shared-library link artifact")
set(STASIS_MONOLITH_NETWORK_INCLUDE_DIR "" CACHE PATH "stasis_network header directory")
set(STASIS_MONOLITH_NETWORK_MODE "" CACHE STRING "stasis_network mode: host, client, or dual")
set(STASIS_MONOLITH_PREBUILT_RUNTIME_DIR "" CACHE PATH "Portable Windows static runtime and graphics bundle for a monolith")
set(STASIS_MONOLITH_ADAPTER_SOURCE "" CACHE FILEPATH "Project-owned desktop native adapter C source")
set(STASIS_MONOLITH_ADAPTER_SYSTEM_LINKS "" CACHE STRING "Bounded system libraries for the desktop native adapter")
option(
    STASIS_BUILD_MOBILE_RUNTIME
    "Build the shared SDL renderer mobile runtime core"
    ${STASIS_MOBILE_PLATFORM}
)
set(
    STASIS_MOBILE_RUNTIME_NETWORK_MODE ""
    CACHE STRING "Mobile runtime network mode: empty, host, client, or dual"
)
set(
    STASIS_MOBILE_RUNTIME_NETWORK_INCLUDE_DIR ""
    CACHE PATH "Directory containing stasis_network.h for a network mobile runtime"
)
option(
    STASIS_BUILD_MOBILE_RUNTIME_VARIANTS
    "Build offline, host, client, and dual mobile runtime archives in one build"
    OFF
)
option(STASIS_MOBILE_RUNTIME_BUILD_TESTS "Build mobile runtime lifecycle tests" OFF)
option(
    STASIS_BUILD_IMAGE_DECODER_KIT
    "Build every optional raster decoder as a static library for release kits"
    OFF
)
option(STASIS_SVG_BUILD_TESTS "Build the ThorVG SVG bridge smoke and evaluation tests" OFF)
option(STASIS_GRAPHICS_BUILD_TESTS "Build native renderer contract tests" OFF)
option(
    STASIS_TEST_PRESENTATION_POISON
    "Build test-only native presentation poison, capture, and failure seams"
    OFF
)

if(STASIS_BUILD_MONOLITH)
    set(STASIS_GRAPHICS_BUNDLE_SDL ON CACHE BOOL "" FORCE)
    set(STASIS_GRAPHICS_BUILD_SHARED OFF CACHE BOOL "" FORCE)
    set(STASIS_GRAPHICS_BUILD_STATIC OFF CACHE BOOL "" FORCE)
    set(STASIS_BUILD_RUNNER OFF CACHE BOOL "" FORCE)
    set(STASIS_BUILD_MOBILE_RUNTIME ON CACHE BOOL "" FORCE)
endif()

set(_stasis_monolith_use_prebuilt_dependencies OFF)
set(_stasis_monolith_use_prebuilt_runtime OFF)
if(STASIS_BUILD_MONOLITH AND STASIS_MONOLITH_PREBUILT_RUNTIME_DIR)
    if(NOT WIN32)
        message(FATAL_ERROR "STASIS_MONOLITH_PREBUILT_RUNTIME_DIR is currently supported only on Windows")
    elseif(NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
        message(FATAL_ERROR "STASIS_MONOLITH_PREBUILT_RUNTIME_DIR requires a 64-bit Windows target")
    elseif(NOT MSVC)
        message(FATAL_ERROR "STASIS_MONOLITH_PREBUILT_RUNTIME_DIR requires an MSVC-compatible compiler")
    else()
        set(_stasis_monolith_use_prebuilt_dependencies ON)
        set(_stasis_monolith_prebuilt_lib_dir "${STASIS_MONOLITH_PREBUILT_RUNTIME_DIR}/lib")
        set(_stasis_monolith_prebuilt_include_dir "${STASIS_MONOLITH_PREBUILT_RUNTIME_DIR}/include")
        foreach(_stasis_prebuilt_library IN ITEMS
                SDL3-static.lib
                SDL3_image-static.lib
                stasis_thorvg.lib)
            if(NOT EXISTS "${_stasis_monolith_prebuilt_lib_dir}/${_stasis_prebuilt_library}")
                message(FATAL_ERROR
                    "Prebuilt Windows monolith bundle is missing ${_stasis_monolith_prebuilt_lib_dir}/${_stasis_prebuilt_library}")
            endif()
        endforeach()
        foreach(_stasis_prebuilt_header IN ITEMS SDL3/SDL.h SDL3_image/SDL_image.h)
            if(NOT EXISTS "${_stasis_monolith_prebuilt_include_dir}/${_stasis_prebuilt_header}")
                message(FATAL_ERROR
                    "Prebuilt Windows monolith bundle is missing ${_stasis_monolith_prebuilt_include_dir}/${_stasis_prebuilt_header}")
            endif()
        endforeach()

        if(STASIS_MONOLITH_NETWORK_MODE)
            message(STATUS
                "Using prebuilt Windows graphics dependencies; building the network runtime from source")
        else()
            if(NOT EXISTS "${_stasis_monolith_prebuilt_lib_dir}/stasis_mobile_runtime.lib")
                message(FATAL_ERROR
                    "Prebuilt Windows monolith runtime is missing ${_stasis_monolith_prebuilt_lib_dir}/stasis_mobile_runtime.lib")
            endif()
            set(_stasis_monolith_use_prebuilt_runtime ON)
            message(STATUS "Using prebuilt Windows runtime at ${STASIS_MONOLITH_PREBUILT_RUNTIME_DIR}")
        endif()

        add_library(stasis_thorvg STATIC IMPORTED GLOBAL)
        set_target_properties(stasis_thorvg PROPERTIES
            IMPORTED_LOCATION "${_stasis_monolith_prebuilt_lib_dir}/stasis_thorvg.lib"
            IMPORTED_LINK_INTERFACE_LANGUAGES CXX
            INTERFACE_COMPILE_DEFINITIONS TVG_STATIC
            INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_SOURCE_DIR}/third_party/thorvg/src/bindings/capi"
        )

        add_library(SDL3::SDL3-static STATIC IMPORTED GLOBAL)
        set_target_properties(SDL3::SDL3-static PROPERTIES
            IMPORTED_LOCATION "${_stasis_monolith_prebuilt_lib_dir}/SDL3-static.lib"
            IMPORTED_LINK_INTERFACE_LANGUAGES "C;CXX"
            INTERFACE_INCLUDE_DIRECTORIES "${_stasis_monolith_prebuilt_include_dir}"
            INTERFACE_LINK_LIBRARIES "kernel32;user32;gdi32;winmm;imm32;ole32;oleaut32;version;uuid;advapi32;setupapi;shell32"
        )

        add_library(SDL3_image::SDL3_image-static STATIC IMPORTED GLOBAL)
        set_target_properties(SDL3_image::SDL3_image-static PROPERTIES
            IMPORTED_LOCATION "${_stasis_monolith_prebuilt_lib_dir}/SDL3_image-static.lib"
            IMPORTED_LINK_INTERFACE_LANGUAGES C
            INTERFACE_INCLUDE_DIRECTORIES "${_stasis_monolith_prebuilt_include_dir}"
            INTERFACE_LINK_LIBRARIES SDL3::SDL3-static
        )
    endif()
endif()

if(STASIS_GRAPHICS_BUILD_SHARED OR STASIS_GRAPHICS_BUILD_STATIC OR
   (STASIS_BUILD_MOBILE_RUNTIME AND NOT _stasis_monolith_use_prebuilt_dependencies) OR
   STASIS_SVG_BUILD_TESTS)
    add_subdirectory(third_party/thorvg)
endif()

if(STASIS_SVG_BUILD_TESTS)
    enable_testing()
    add_executable(stasis_svg_smoke tests/stasis_svg_smoke.cpp stasis_svg.cpp)
    target_link_libraries(stasis_svg_smoke PRIVATE stasis_thorvg)
    add_test(
        NAME stasis_svg_smoke
        COMMAND stasis_svg_smoke "${CMAKE_CURRENT_LIST_DIR}/tests/fixtures/viewport-clip.svg"
    )
    add_executable(stasis_svg_bench tests/stasis_svg_bench.cpp stasis_svg.cpp)
    target_compile_features(stasis_svg_bench PRIVATE cxx_std_14)
    target_link_libraries(stasis_svg_bench PRIVATE stasis_thorvg)
    add_test(
        NAME stasis_svg_bench
        COMMAND stasis_svg_bench
            "${CMAKE_CURRENT_LIST_DIR}/tests/fixtures/viewport-clip.svg"
            40 20 "${CMAKE_CURRENT_BINARY_DIR}/stasis_svg_bench.rgba" 2
    )
endif()

# Find graphics deps only when building graphics targets.
if(STASIS_GRAPHICS_BUILD_SHARED OR STASIS_GRAPHICS_BUILD_STATIC OR STASIS_BUILD_MOBILE_RUNTIME)
    if(STASIS_GRAPHICS_BUNDLE_SDL AND NOT _stasis_monolith_use_prebuilt_dependencies)
        include(FetchContent)
        if(DEFINED ENV{STASIS_SDL3_SOURCE} AND NOT "$ENV{STASIS_SDL3_SOURCE}" STREQUAL "")
            set(FETCHCONTENT_SOURCE_DIR_STASIS_SDL3 "$ENV{STASIS_SDL3_SOURCE}")
        endif()
        if(DEFINED ENV{STASIS_SDL3_IMAGE_SOURCE} AND NOT "$ENV{STASIS_SDL3_IMAGE_SOURCE}" STREQUAL "")
            set(FETCHCONTENT_SOURCE_DIR_STASIS_SDL3_IMAGE "$ENV{STASIS_SDL3_IMAGE_SOURCE}")
        endif()
        set(CMAKE_POSITION_INDEPENDENT_CODE ON)
        set(SDL_SHARED OFF CACHE BOOL "" FORCE)
        set(SDL_STATIC ON CACHE BOOL "" FORCE)
        set(SDL_GPU OFF CACHE BOOL "" FORCE)
        set(SDL_CAMERA OFF CACHE BOOL "" FORCE)
        set(SDL_JOYSTICK OFF CACHE BOOL "" FORCE)
        set(SDL_HAPTIC OFF CACHE BOOL "" FORCE)
        set(SDL_HIDAPI OFF CACHE BOOL "" FORCE)
        set(SDL_POWER OFF CACHE BOOL "" FORCE)
        set(SDL_SENSOR OFF CACHE BOOL "" FORCE)
        set(SDL_DIALOG OFF CACHE BOOL "" FORCE)
        set(SDL_TRAY OFF CACHE BOOL "" FORCE)
        set(SDL_VULKAN OFF CACHE BOOL "" FORCE)
        set(SDL_RENDER_VULKAN OFF CACHE BOOL "" FORCE)
        set(SDL_RENDER_GPU OFF CACHE BOOL "" FORCE)
        set(SDL_TEST OFF CACHE BOOL "" FORCE)
        set(SDL_TEST_LIBRARY OFF CACHE BOOL "" FORCE)
        set(SDL_TESTS OFF CACHE BOOL "" FORCE)
        set(SDL_DISABLE_INSTALL ON CACHE BOOL "" FORCE)
        FetchContent_Declare(
            stasis_sdl3
            URL https://github.com/libsdl-org/SDL/releases/download/release-3.4.10/SDL3-3.4.10.tar.gz
            URL_HASH SHA256=12b34280415ec8418c864408b93d008a20a6530687ee613d60bfbd20411f2785
            DOWNLOAD_EXTRACT_TIMESTAMP TRUE
        )
        FetchContent_MakeAvailable(stasis_sdl3)

        set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_INSTALL OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_SAMPLES OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_TESTS OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_VENDORED OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_BACKEND_STB ON CACHE BOOL "" FORCE)
        set(SDLIMAGE_BACKEND_IMAGEIO OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_ANI OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_AVIF OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_BMP OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_GIF OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_JPG OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_JXL OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_LBM OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_PCX OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_PNG ON CACHE BOOL "" FORCE)
        set(SDLIMAGE_PNM OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_QOI OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_SVG OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_TGA OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_TIF OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_WEBP OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_XCF OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_XPM OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_XV OFF CACHE BOOL "" FORCE)
        set(SDLIMAGE_PNG_LIBPNG OFF CACHE BOOL "" FORCE)
        FetchContent_Declare(
            stasis_sdl3_image
            URL https://github.com/libsdl-org/SDL_image/releases/download/release-3.4.4/SDL3_image-3.4.4.tar.gz
            URL_HASH SHA256=29751304a13d25ac513f24305fa25b06a6edd9607718c90129b8350d35fc5573
            DOWNLOAD_EXTRACT_TIMESTAMP TRUE
        )
        FetchContent_MakeAvailable(stasis_sdl3_image)
    endif()

    if(NOT _stasis_monolith_use_prebuilt_dependencies)
        # Find SDL3 (via vcpkg, system package, or the pinned bundled family).
        if(NOT TARGET SDL3::SDL3 AND NOT TARGET SDL3::SDL3-static)
            find_package(SDL3 CONFIG REQUIRED)
        endif()
        if(NOT TARGET SDL3_image::SDL3_image AND NOT TARGET SDL3_image::SDL3_image-static)
            find_package(SDL3_image CONFIG REQUIRED)
        endif()
    endif()

endif()

if(STASIS_GRAPHICS_BUILD_TESTS)
    enable_testing()
    add_executable(stasis_mixed_quad_planner_test tests/stasis_mixed_quad_planner_test.c)
    if(NOT WIN32)
        target_link_libraries(stasis_mixed_quad_planner_test PRIVATE m)
    endif()
    add_test(NAME stasis_mixed_quad_planner_test COMMAND stasis_mixed_quad_planner_test)
    add_executable(stasis_package_provenance_test tests/stasis_package_provenance_test.c)
    target_include_directories(stasis_package_provenance_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    if(WIN32)
        target_compile_definitions(stasis_package_provenance_test PRIVATE _CRT_SECURE_NO_WARNINGS)
    endif()
    add_test(NAME stasis_package_provenance_contract COMMAND stasis_package_provenance_test)
endif()

function(configure_stasis_target target is_static)
    target_sources(${target} PRIVATE stasis_graphics.c stasis_image_writer.c stasis_audio_assets.c stasis_platform_services.c stasis_svg.cpp cJSON.c)
    # Isolated objects: static 2D packages never reference the scene entry.
    target_sources(${target} PRIVATE stasis_scene3d.c)
    # The recorder uses the shared graphics runtime. Keep the CPU rasterizer
    # out of direct-bound game executables and mobile archives.
    if(NOT is_static)
        target_sources(${target} PRIVATE stasis_scene3d_software.c)
        target_compile_definitions(${target} PRIVATE STASIS_SCENE3D_SOFTWARE)
    endif()
    if(WIN32)
        target_sources(${target} PRIVATE stasis_scene3d_d3d11.cpp)
    elseif(ANDROID)
        target_sources(${target} PRIVATE stasis_scene3d_gles.c)
    elseif(IOS)
        target_sources(${target} PRIVATE stasis_scene3d_metal.m)
        set_source_files_properties(stasis_scene3d_metal.m PROPERTIES COMPILE_OPTIONS "-fobjc-arc")
        target_link_libraries(${target} PRIVATE "-framework Metal" "-framework QuartzCore")
    endif()
    target_compile_definitions(${target} PRIVATE STASIS_RELEASE_ID="${STASIS_RELEASE_ID}")
    target_compile_definitions(${target} PRIVATE STASIS_BUILD_FINGERPRINT="${STASIS_BUILD_FINGERPRINT}")
    if(STASIS_TEST_PRESENTATION_POISON)
        target_compile_definitions(${target} PRIVATE STASIS_TEST_PRESENTATION_POISON)
    endif()
    target_link_libraries(${target} PRIVATE
        stasis_thorvg
        $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>
        $<IF:$<TARGET_EXISTS:SDL3_image::SDL3_image>,SDL3_image::SDL3_image,SDL3_image::SDL3_image-static>
    )

    if(NOT WIN32)
        target_link_libraries(${target} PRIVATE m)
    endif()

    if(WIN32)
        target_compile_definitions(${target} PRIVATE _CRT_SECURE_NO_WARNINGS CJSON_HIDE_SYMBOLS)
    endif()

    if(NOT WIN32 AND (CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64|i[3-6]86"))
        # Defensive stack realignment for callers that don't maintain 16-byte alignment (e.g., some JIT/AOT runtimes).
        target_compile_options(${target} PRIVATE -mstackrealign)
    endif()

    if(${is_static})
        target_compile_definitions(${target} PRIVATE STASIS_GRAPHICS_STATIC)
    else()
        target_compile_definitions(${target} PRIVATE STASIS_GRAPHICS_BUILDING_DLL=1)
    endif()
endfunction()

if(STASIS_BUILD_IMAGE_DECODER_KIT)
    stasis_add_static_image_decoder(jpg)
    stasis_add_static_image_decoder(webp)
endif()
if(NOT _stasis_monolith_use_prebuilt_dependencies)
    foreach(_stasis_format IN LISTS STASIS_IMAGE_DECODERS)
        stasis_add_static_image_decoder(${_stasis_format})
    endforeach()
endif()

if(STASIS_GRAPHICS_BUILD_SHARED)
    add_library(stasis_graphics SHARED)
    configure_stasis_target(stasis_graphics OFF)
    target_compile_definitions(stasis_graphics PRIVATE STASIS_IMAGE_PLUGINS=1)
    if(NOT WIN32)
        target_compile_definitions(stasis_graphics PRIVATE _GNU_SOURCE)
        target_link_libraries(stasis_graphics PRIVATE ${CMAKE_DL_LIBS})
    endif()
    stasis_add_image_decoder_plugin(jpg stasis_graphics)
    stasis_add_image_decoder_plugin(webp stasis_graphics)

    # On Windows, use .def file for explicit exports
    if(WIN32)
        target_sources(stasis_graphics PRIVATE stasis_graphics.def)
    endif()

    set_target_properties(stasis_graphics PROPERTIES
        RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
        LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
        ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
    )
    install(TARGETS stasis_graphics
        RUNTIME DESTINATION bin
        LIBRARY DESTINATION lib
    )
endif()

if(STASIS_GRAPHICS_BUILD_STATIC)
    add_library(stasis_graphics_static STATIC)
    configure_stasis_target(stasis_graphics_static ON)
    set_target_properties(stasis_graphics_static PROPERTIES
        ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/Release"
        ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/Release"
        ARCHIVE_OUTPUT_DIRECTORY_DEBUG "${CMAKE_BINARY_DIR}/Debug"
    )
    install(TARGETS stasis_graphics_static
        ARCHIVE DESTINATION lib
    )
endif()

if(STASIS_GRAPHICS_BUILD_TESTS AND TARGET stasis_graphics_static)
    add_executable(
        stasis_window_placement_test
        tests/stasis_window_placement_test.c
    )
    target_link_libraries(stasis_window_placement_test PRIVATE stasis_graphics_static)
    add_test(NAME stasis_window_placement_contract COMMAND stasis_window_placement_test)
    add_executable(stasis_svg_alpha_contract_test tests/stasis_svg_alpha_contract_test.c)
    target_link_libraries(stasis_svg_alpha_contract_test PRIVATE stasis_graphics_static)
    add_test(
        NAME stasis_svg_alpha_contract
        COMMAND stasis_svg_alpha_contract_test
            "${CMAKE_CURRENT_LIST_DIR}/tests/fixtures/viewport-clip.svg"
    )
    if(WIN32)
        set_tests_properties(
            stasis_window_placement_contract
            PROPERTIES ENVIRONMENT "SDL_VIDEODRIVER=windows;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy"
        )
    else()
        set_tests_properties(
            stasis_window_placement_contract
            PROPERTIES ENVIRONMENT "SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy"
        )
    endif()
endif()

if(STASIS_BUILD_MOBILE_RUNTIME)
    function(add_stasis_mobile_runtime target mode)
        add_library(
            ${target} STATIC
            stasis_mobile_runtime.c
            stasis_mobile_aot_runtime.c
            stasis_replay_consumer.c
        )
        configure_stasis_target(${target} ON)
        set_property(TARGET ${target} PROPERTY C_STANDARD 11)
        set_property(TARGET ${target} PROPERTY C_STANDARD_REQUIRED ON)
        if(MSVC)
            target_compile_options(${target} PRIVATE /experimental:c11atomics)
        endif()
        target_include_directories(${target} PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
        set_target_properties(${target} PROPERTIES
            POSITION_INDEPENDENT_CODE ON
            ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/mobile"
        )
        if(mode)
            target_include_directories(
                ${target} PRIVATE "${STASIS_MOBILE_RUNTIME_NETWORK_INCLUDE_DIR}")
            if(mode STREQUAL "dual")
                target_compile_definitions(${target} PRIVATE
                    STASIS_NETWORK_ENABLED=1 STASIS_NETWORK_CLIENT_ENABLED=1)
            elseif(mode STREQUAL "host")
                target_compile_definitions(${target} PRIVATE STASIS_NETWORK_ENABLED=1)
            elseif(mode STREQUAL "client")
                target_compile_definitions(${target} PRIVATE STASIS_NETWORK_CLIENT_ENABLED=1)
            else()
                message(FATAL_ERROR "mobile runtime mode must be empty, host, client, or dual")
            endif()
        endif()
    endfunction()

    if(STASIS_BUILD_MOBILE_RUNTIME_VARIANTS OR STASIS_MOBILE_RUNTIME_NETWORK_MODE)
        if(NOT EXISTS "${STASIS_MOBILE_RUNTIME_NETWORK_INCLUDE_DIR}/stasis_network.h")
            message(FATAL_ERROR
                "STASIS_MOBILE_RUNTIME_NETWORK_INCLUDE_DIR must contain stasis_network.h")
        endif()
    endif()

    if(_stasis_monolith_use_prebuilt_runtime)
        add_library(stasis_mobile_runtime STATIC IMPORTED GLOBAL)
        set_target_properties(stasis_mobile_runtime PROPERTIES
            IMPORTED_LOCATION "${_stasis_monolith_prebuilt_lib_dir}/stasis_mobile_runtime.lib"
            IMPORTED_LINK_INTERFACE_LANGUAGES "C;CXX"
            INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_SOURCE_DIR}"
            INTERFACE_LINK_LIBRARIES "stasis_thorvg;SDL3_image::SDL3_image-static"
        )
    elseif(STASIS_BUILD_MOBILE_RUNTIME_VARIANTS)
        add_stasis_mobile_runtime(stasis_mobile_runtime_offline "")
        add_stasis_mobile_runtime(stasis_mobile_runtime_host "host")
        add_stasis_mobile_runtime(stasis_mobile_runtime_client "client")
        add_stasis_mobile_runtime(stasis_mobile_runtime_dual "dual")
    else()
        add_stasis_mobile_runtime(
            stasis_mobile_runtime "${STASIS_MOBILE_RUNTIME_NETWORK_MODE}")
        install(TARGETS stasis_mobile_runtime ARCHIVE DESTINATION lib)
    endif()
    install(
        FILES stasis_asset_path.h stasis_mobile_runtime.h stasis_mobile_aot_runtime.h
              stasis_replay_consumer.h
              stasis_network_join_card.h stasis_performance_metrics.h stasis_package_provenance_reader.h
              stasis_platform_services.h
        DESTINATION include
    )
endif()

if(STASIS_GRAPHICS_BUILD_TESTS AND (TARGET stasis_graphics_static OR TARGET stasis_graphics))
    add_executable(stasis_scene3d_frame_test tests/stasis_scene3d_frame_test.c)
    target_link_libraries(stasis_scene3d_frame_test PRIVATE
        $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>)
    add_test(NAME stasis_scene3d_frame_contract COMMAND stasis_scene3d_frame_test)

    add_executable(stasis_scene3d_software_test tests/stasis_scene3d_software_test.c stasis_scene3d_software.c)
    target_link_libraries(stasis_scene3d_software_test PRIVATE
        $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>)
    if(UNIX AND NOT APPLE)
        target_link_libraries(stasis_scene3d_software_test PRIVATE m)
    endif()
    add_test(NAME stasis_scene3d_software_contract COMMAND stasis_scene3d_software_test)

    add_executable(stasis_sprite_atlas_reservation_test tests/stasis_sprite_atlas_reservation_test.c)
    if(TARGET stasis_graphics_static)
        target_link_libraries(stasis_sprite_atlas_reservation_test PRIVATE stasis_graphics_static)
    else()
        target_link_libraries(stasis_sprite_atlas_reservation_test PRIVATE stasis_graphics)
        set_target_properties(stasis_sprite_atlas_reservation_test PROPERTIES
            RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
    endif()
    target_compile_definitions(stasis_sprite_atlas_reservation_test PRIVATE
        STASIS_TEST_SPRITE_PATH="${CMAKE_CURRENT_SOURCE_DIR}/../samples/sprite_sheet_animation/assets/sprite_sheet_2x2.png")
    add_test(NAME stasis_sprite_atlas_reservation_test COMMAND stasis_sprite_atlas_reservation_test)
    set_tests_properties(stasis_sprite_atlas_reservation_test PROPERTIES
        ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy")

    add_executable(stasis_sprite_slot_resize_test tests/stasis_sprite_slot_resize_test.c)
    if(TARGET stasis_graphics_static)
        target_link_libraries(stasis_sprite_slot_resize_test PRIVATE stasis_graphics_static)
    else()
        target_link_libraries(stasis_sprite_slot_resize_test PRIVATE stasis_graphics)
        set_target_properties(stasis_sprite_slot_resize_test PROPERTIES
            RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
    endif()
    target_include_directories(stasis_sprite_slot_resize_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    target_compile_definitions(stasis_sprite_slot_resize_test PRIVATE
        STASIS_TEST_SPRITE_PATH="${CMAKE_CURRENT_SOURCE_DIR}/../samples/sprite_sheet_animation/assets/sprite_sheet_2x2.png")
    add_test(NAME stasis_sprite_slot_resize_test COMMAND stasis_sprite_slot_resize_test)
    set_tests_properties(stasis_sprite_slot_resize_test PROPERTIES
        ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy"
        TIMEOUT 60)

    # Shared runtime: decoders load from the libraries beside it. Static
    # runtime: they are linked and registered the way a final build does it.
    add_executable(stasis_image_formats_test tests/stasis_image_formats_test.c)
    if(TARGET stasis_graphics)
        target_link_libraries(stasis_image_formats_test PRIVATE stasis_graphics)
        set_target_properties(stasis_image_formats_test PROPERTIES
            RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
    else()
        stasis_add_static_image_decoder(jpg)
        stasis_add_static_image_decoder(webp)
        target_link_libraries(stasis_image_formats_test PRIVATE
            stasis_graphics_static stasis_image_jpg stasis_image_webp)
        target_compile_definitions(stasis_image_formats_test PRIVATE
            STASIS_LINK_IMAGE_JPG=1 STASIS_LINK_IMAGE_WEBP=1)
    endif()
    target_link_libraries(stasis_image_formats_test PRIVATE
        $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>)
    target_include_directories(stasis_image_formats_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    target_compile_definitions(stasis_image_formats_test PRIVATE
        STASIS_TEST_IMAGE_DIR="${CMAKE_CURRENT_SOURCE_DIR}/tests/fixtures/image-formats"
        STASIS_TEST_IMAGE_OUTPUT="${CMAKE_CURRENT_BINARY_DIR}/image-formats-frame.bmp")
    add_test(NAME stasis_image_formats_contract COMMAND stasis_image_formats_test)
    set_tests_properties(stasis_image_formats_contract PROPERTIES
        ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy"
        TIMEOUT 60)

    if(NOT STASIS_MOBILE_PLATFORM)
        get_filename_component(_stasis_repo_root "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
        get_filename_component(_stasis_code_root "${_stasis_repo_root}/.." ABSOLUTE)
        set(_atlas_test_asset_root "${CMAKE_CURRENT_SOURCE_DIR}/../samples/sprite_sheet_animation")
        set(_atlas_test_small_path "/assets/sprite_sheet_2x2.png")
        set(_atlas_test_dog_path "/assets/sprite_sheet_2x2.png")
        set(_atlas_test_dog_run_path "/assets/sprite_sheet_2x2.png")
        set(_atlas_test_small_width 24)
        set(_atlas_test_small_height 36)
        set(_atlas_test_dog_width 40)
        set(_atlas_test_dog_height 60)
        set(_atlas_test_dog_run_width 10)
        set(_atlas_test_dog_run_height 15)
        if(DEFINED STASIS_ATLAS_TEST_SHEEPHERDER_ROOT AND
           EXISTS "${STASIS_ATLAS_TEST_SHEEPHERDER_ROOT}/assets/generated/sheep.png" AND
           EXISTS "${STASIS_ATLAS_TEST_SHEEPHERDER_ROOT}/assets/generated/dog.png" AND
           EXISTS "${STASIS_ATLAS_TEST_SHEEPHERDER_ROOT}/assets/generated/dog-run-1.png")
            set(_atlas_test_asset_root "${STASIS_ATLAS_TEST_SHEEPHERDER_ROOT}")
        elseif(EXISTS "${_stasis_code_root}/SheepHerder/assets/generated/sheep.png" AND
               EXISTS "${_stasis_code_root}/SheepHerder/assets/generated/dog.png" AND
               EXISTS "${_stasis_code_root}/SheepHerder/assets/generated/dog-run-1.png")
            set(_atlas_test_asset_root "${_stasis_code_root}/SheepHerder")
        endif()
        if(_atlas_test_asset_root MATCHES "SheepHerder")
            set(_atlas_test_small_path "/assets/generated/sheep.png")
            set(_atlas_test_dog_path "/assets/generated/dog.png")
            set(_atlas_test_dog_run_path "/assets/generated/dog-run-1.png")
            set(_atlas_test_dog_run_width 40)
            set(_atlas_test_dog_run_height 60)
        endif()
        file(TO_CMAKE_PATH "${_atlas_test_asset_root}" _atlas_test_asset_root)
        file(TO_CMAKE_PATH "${CMAKE_CURRENT_BINARY_DIR}/atlas-affinity-native-query-v1.json"
            _atlas_test_snapshot_path)
        file(TO_CMAKE_PATH "${CMAKE_CURRENT_BINARY_DIR}/atlas-affinity-native-before.png"
            _atlas_test_before_png)
        file(TO_CMAKE_PATH "${CMAKE_CURRENT_BINARY_DIR}/atlas-affinity-native-after.png"
            _atlas_test_after_png)
        add_executable(stasis_sprite_atlas_staging_test tests/stasis_sprite_atlas_staging_test.c)
        if(TARGET stasis_graphics_static)
            target_link_libraries(stasis_sprite_atlas_staging_test PRIVATE stasis_graphics_static)
            target_compile_definitions(stasis_graphics_static PRIVATE STASIS_ATLAS_TEST_HOOKS=1)
        else()
            target_link_libraries(stasis_sprite_atlas_staging_test PRIVATE stasis_graphics)
            target_compile_definitions(stasis_graphics PRIVATE STASIS_ATLAS_TEST_HOOKS=1)
            set_target_properties(stasis_sprite_atlas_staging_test PROPERTIES
                RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
        endif()
        target_link_libraries(stasis_sprite_atlas_staging_test PRIVATE $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>)
        target_include_directories(stasis_sprite_atlas_staging_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
        target_compile_definitions(stasis_sprite_atlas_staging_test PRIVATE
            STASIS_ATLAS_TEST_ASSET_ROOT="${_atlas_test_asset_root}"
            STASIS_ATLAS_TEST_SMALL_PATH="${_atlas_test_small_path}"
            STASIS_ATLAS_TEST_DOG_PATH="${_atlas_test_dog_path}"
            STASIS_ATLAS_TEST_DOG_RUN_PATH="${_atlas_test_dog_run_path}"
            STASIS_ATLAS_TEST_SMALL_WIDTH=${_atlas_test_small_width}
            STASIS_ATLAS_TEST_SMALL_HEIGHT=${_atlas_test_small_height}
            STASIS_ATLAS_TEST_DOG_WIDTH=${_atlas_test_dog_width}
            STASIS_ATLAS_TEST_DOG_HEIGHT=${_atlas_test_dog_height}
            STASIS_ATLAS_TEST_DOG_RUN_WIDTH=${_atlas_test_dog_run_width}
            STASIS_ATLAS_TEST_DOG_RUN_HEIGHT=${_atlas_test_dog_run_height}
            STASIS_ATLAS_TEST_SNAPSHOT_PATH="${_atlas_test_snapshot_path}"
            STASIS_ATLAS_TEST_BEFORE_PNG="${_atlas_test_before_png}"
            STASIS_ATLAS_TEST_AFTER_PNG="${_atlas_test_after_png}")
        add_test(NAME stasis_sprite_atlas_staging_contract COMMAND stasis_sprite_atlas_staging_test)
        set_tests_properties(stasis_sprite_atlas_staging_contract PROPERTIES
            ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy;STASIS_ENABLE_TEST_INPUT=1;STASIS_ASSET_ROOT=${_atlas_test_asset_root}"
            TIMEOUT 120)

        add_executable(
            stasis_sprite_atlas_lifecycle_test
            tests/stasis_sprite_atlas_lifecycle_test.c)
        if(TARGET stasis_graphics_static)
            target_link_libraries(stasis_sprite_atlas_lifecycle_test PRIVATE stasis_graphics_static)
        else()
            target_link_libraries(stasis_sprite_atlas_lifecycle_test PRIVATE stasis_graphics)
            set_target_properties(stasis_sprite_atlas_lifecycle_test PROPERTIES
                RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
        endif()
        target_link_libraries(stasis_sprite_atlas_lifecycle_test PRIVATE $<IF:$<TARGET_EXISTS:SDL3::SDL3>,SDL3::SDL3,SDL3::SDL3-static>)
        target_include_directories(stasis_sprite_atlas_lifecycle_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
        target_compile_definitions(stasis_sprite_atlas_lifecycle_test PRIVATE
            STASIS_ATLAS_TEST_ASSET_ROOT="${_atlas_test_asset_root}"
            STASIS_ATLAS_TEST_SMALL_PATH="${_atlas_test_small_path}"
            STASIS_ATLAS_TEST_BEFORE_PNG="${CMAKE_CURRENT_BINARY_DIR}/atlas-seal-before.png"
            STASIS_ATLAS_TEST_AFTER_PNG="${CMAKE_CURRENT_BINARY_DIR}/atlas-seal-after.png")
        add_test(NAME stasis_sprite_atlas_lifecycle_contract COMMAND stasis_sprite_atlas_lifecycle_test)
        set_tests_properties(stasis_sprite_atlas_lifecycle_contract PROPERTIES
            ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy;STASIS_ENABLE_TEST_INPUT=1;STASIS_ASSET_ROOT=${_atlas_test_asset_root}"
            TIMEOUT 120)
    endif()

    if(WIN32)
        add_executable(stasis_console_launch_test tests/stasis_console_launch_test.c)
        if(TARGET stasis_graphics_static)
            target_link_libraries(stasis_console_launch_test PRIVATE stasis_graphics_static user32)
        else()
            target_link_libraries(stasis_console_launch_test PRIVATE stasis_graphics user32)
            set_target_properties(stasis_console_launch_test PROPERTIES
                RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
        endif()
        add_test(NAME stasis_console_launch_contract COMMAND stasis_console_launch_test)
        set_tests_properties(stasis_console_launch_contract PROPERTIES TIMEOUT 30 SKIP_RETURN_CODE 77)
    endif()
endif()

if(STASIS_BUILD_MONOLITH)
    if(NOT WIN32 AND NOT APPLE AND NOT CMAKE_SYSTEM_NAME STREQUAL "Linux")
        message(FATAL_ERROR "The desktop production monolith supports Windows, Linux, and macOS")
    endif()
    if(NOT STASIS_MONOLITH_AOT_DIR OR NOT EXISTS "${STASIS_MONOLITH_AOT_DIR}/published_aot_objects.cmake")
        message(FATAL_ERROR "STASIS_MONOLITH_AOT_DIR must contain published_aot_objects.cmake")
    endif()
    if(NOT STASIS_MONOLITH_MAIN_SOURCE OR NOT EXISTS "${STASIS_MONOLITH_MAIN_SOURCE}")
        message(FATAL_ERROR "STASIS_MONOLITH_MAIN_SOURCE must name the generated production host")
    endif()
    if(STASIS_MONOLITH_ADAPTER_SOURCE AND NOT EXISTS "${STASIS_MONOLITH_ADAPTER_SOURCE}")
        message(FATAL_ERROR "STASIS_MONOLITH_ADAPTER_SOURCE must name the captured project adapter")
    endif()
    set(_stasis_monolith_adapter_sources)
    if(STASIS_MONOLITH_ADAPTER_SOURCE)
        list(APPEND _stasis_monolith_adapter_sources "${STASIS_MONOLITH_ADAPTER_SOURCE}")
    endif()
    include("${STASIS_MONOLITH_AOT_DIR}/published_aot_objects.cmake")
    add_executable(
        stasis_monolith
        "${STASIS_MONOLITH_MAIN_SOURCE}"
        ${_stasis_monolith_adapter_sources}
        "${STASIS_MONOLITH_AOT_DIR}/published_aot_bindings.c"
        ${STASIS_PUBLISHED_AOT_OBJECTS}
        stasis_runner.manifest
    )
    target_compile_definitions(stasis_monolith PRIVATE STASIS_DESKTOP_MONOLITH=1)
    if(NOT STASIS_IMAGE_DECODERS AND NOT _stasis_monolith_use_prebuilt_runtime)
        target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_IMAGE_NO_DECODERS=1)
    endif()
    if(STASIS_MONOLITH_ADAPTER_SOURCE)
        target_compile_definitions(stasis_monolith PRIVATE STASIS_DESKTOP_NATIVE_ADAPTER=1)
        target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_DESKTOP_NATIVE_ADAPTER=1)
    elseif(STASIS_MONOLITH_ADAPTER_SYSTEM_LINKS)
        message(FATAL_ERROR "STASIS_MONOLITH_ADAPTER_SYSTEM_LINKS requires STASIS_MONOLITH_ADAPTER_SOURCE")
    endif()
    target_include_directories(
        stasis_monolith
        PRIVATE "${STASIS_MONOLITH_AOT_DIR}" "${CMAKE_CURRENT_SOURCE_DIR}")
    target_link_libraries(stasis_monolith PRIVATE stasis_mobile_runtime)
    if(_stasis_monolith_use_prebuilt_dependencies)
        foreach(_stasis_format IN LISTS STASIS_IMAGE_DECODERS)
            set(_stasis_decoder "${_stasis_monolith_prebuilt_lib_dir}/stasis_image_${_stasis_format}.lib")
            if(NOT EXISTS "${_stasis_decoder}")
                message(FATAL_ERROR
                    "This game ships ${_stasis_format} images, but the prebuilt Windows runtime is missing ${_stasis_decoder}")
            endif()
            add_library(stasis_image_${_stasis_format} STATIC IMPORTED)
            set_target_properties(stasis_image_${_stasis_format} PROPERTIES
                IMPORTED_LOCATION "${_stasis_decoder}")
        endforeach()
    endif()
    stasis_link_image_decoders(stasis_monolith)
    if(STASIS_MONOLITH_ADAPTER_SYSTEM_LINKS)
        stasis_resolve_desktop_adapter_system_links(
            _stasis_monolith_adapter_system_links
            ${STASIS_MONOLITH_ADAPTER_SYSTEM_LINKS})
        if("Threads::Threads" IN_LIST _stasis_monolith_adapter_system_links)
            find_package(Threads REQUIRED)
        endif()
        target_link_libraries(stasis_monolith PRIVATE ${_stasis_monolith_adapter_system_links})
    endif()
    if(NOT _stasis_monolith_use_prebuilt_runtime)
        target_link_libraries(
            stasis_monolith
            PRIVATE
                SDL3::SDL3-static
                SDL3_image::SDL3_image-static
        )
    endif()
    if(STASIS_MONOLITH_NETWORK_LIBRARY OR STASIS_MONOLITH_NETWORK_INCLUDE_DIR)
        if(NOT STASIS_MONOLITH_NETWORK_LIBRARY OR NOT EXISTS "${STASIS_MONOLITH_NETWORK_LIBRARY}")
            message(FATAL_ERROR "STASIS_MONOLITH_NETWORK_LIBRARY must name the built stasis_network library")
        endif()
        if(NOT STASIS_MONOLITH_NETWORK_INCLUDE_DIR OR
           NOT EXISTS "${STASIS_MONOLITH_NETWORK_INCLUDE_DIR}/stasis_network.h")
            message(FATAL_ERROR "STASIS_MONOLITH_NETWORK_INCLUDE_DIR must contain stasis_network.h")
        endif()
        if(STASIS_MONOLITH_NETWORK_MODE STREQUAL "host")
            target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_NETWORK_ENABLED=1)
            target_compile_definitions(stasis_monolith PRIVATE STASIS_NETWORK_ENABLED=1)
        elseif(STASIS_MONOLITH_NETWORK_MODE STREQUAL "client")
            target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_NETWORK_CLIENT_ENABLED=1)
            target_compile_definitions(stasis_monolith PRIVATE STASIS_NETWORK_CLIENT_ENABLED=1)
        elseif(STASIS_MONOLITH_NETWORK_MODE STREQUAL "dual")
            target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_NETWORK_ENABLED=1 STASIS_NETWORK_CLIENT_ENABLED=1)
            target_compile_definitions(stasis_monolith PRIVATE STASIS_NETWORK_ENABLED=1 STASIS_NETWORK_CLIENT_ENABLED=1)
        else()
            message(FATAL_ERROR "STASIS_MONOLITH_NETWORK_MODE must be host, client, or dual when native networking is linked")
        endif()
        target_include_directories(stasis_mobile_runtime PRIVATE "${STASIS_MONOLITH_NETWORK_INCLUDE_DIR}")
        target_include_directories(stasis_monolith PRIVATE "${STASIS_MONOLITH_NETWORK_INCLUDE_DIR}")
        target_link_libraries(stasis_monolith PRIVATE "${STASIS_MONOLITH_NETWORK_LIBRARY}")
        if(APPLE)
            set_property(TARGET stasis_monolith APPEND PROPERTY BUILD_RPATH "@executable_path/../Frameworks")
            set_property(TARGET stasis_monolith APPEND PROPERTY INSTALL_RPATH "@executable_path/../Frameworks")
        elseif(UNIX)
            set_property(TARGET stasis_monolith APPEND PROPERTY BUILD_RPATH "$ORIGIN")
            set_property(TARGET stasis_monolith APPEND PROPERTY INSTALL_RPATH "$ORIGIN")
        endif()
        if(WIN32)
            target_link_libraries(stasis_monolith PRIVATE ws2_32 iphlpapi bcrypt userenv ntdll)
        elseif(APPLE)
            target_link_libraries(
                stasis_monolith PRIVATE
                "-framework Security"
                "-framework CoreFoundation"
                resolv
            )
        else()
            find_package(Threads REQUIRED)
            target_link_libraries(stasis_monolith PRIVATE ${CMAKE_DL_LIBS} Threads::Threads m)
        endif()
    endif()
    if(NOT _stasis_monolith_use_prebuilt_runtime)
        set_property(TARGET stasis_monolith PROPERTY INTERPROCEDURAL_OPTIMIZATION_RELEASE TRUE)
    endif()
    if(MSVC)
        target_compile_options(stasis_monolith PRIVATE /O1 /Gy /Gw)
        target_link_options(stasis_monolith PRIVATE /OPT:REF /OPT:ICF)
    else()
        target_compile_options(stasis_monolith PRIVATE -Os -ffunction-sections -fdata-sections)
        if(APPLE)
            target_link_options(stasis_monolith PRIVATE -Wl,-dead_strip)
        else()
            target_link_options(stasis_monolith PRIVATE -Wl,--gc-sections)
        endif()
    endif()
    set_target_properties(stasis_monolith PROPERTIES
        OUTPUT_NAME "${STASIS_MONOLITH_OUTPUT_NAME}"
        RUNTIME_OUTPUT_DIRECTORY "${STASIS_MONOLITH_OUTPUT_DIR}"
        RUNTIME_OUTPUT_DIRECTORY_RELEASE "${STASIS_MONOLITH_OUTPUT_DIR}"
    )
endif()

if(STASIS_MOBILE_RUNTIME_BUILD_TESTS)
    enable_testing()
    add_executable(
        stasis_image_writer_test
        tests/stasis_image_writer_test.c
        stasis_image_writer.c
    )
    target_include_directories(stasis_image_writer_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    if(WIN32)
        target_compile_definitions(stasis_image_writer_test PRIVATE _CRT_SECURE_NO_WARNINGS)
    endif()
    add_test(NAME stasis_image_writer_contract COMMAND stasis_image_writer_test)
    add_executable(
        stasis_audio_ring_test
        tests/stasis_audio_ring_test.c
        stasis_audio_ring.c
    )
    target_include_directories(stasis_audio_ring_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    set_property(TARGET stasis_audio_ring_test PROPERTY C_STANDARD 11)
    set_property(TARGET stasis_audio_ring_test PROPERTY C_STANDARD_REQUIRED ON)
    if(MSVC)
        target_compile_options(stasis_audio_ring_test PRIVATE /experimental:c11atomics)
    endif()
    add_test(NAME stasis_audio_ring_contract COMMAND stasis_audio_ring_test)
    add_executable(
        stasis_audio_assets_test
        tests/stasis_audio_assets_test.c
        stasis_audio_assets.c
    )
    target_include_directories(stasis_audio_assets_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    target_compile_definitions(
        stasis_audio_assets_test
        PRIVATE STASIS_TEST_MP3_PATH="${CMAKE_CURRENT_SOURCE_DIR}/../samples/audio_asset_playback/assets/tone.mp3"
    )
    if(NOT WIN32)
        target_link_libraries(stasis_audio_assets_test PRIVATE m)
    endif()
    add_test(NAME stasis_audio_assets_contract COMMAND stasis_audio_assets_test)
    add_executable(
        stasis_render_contract_test
        tests/stasis_render_contract_test.c
    )
    target_include_directories(stasis_render_contract_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_render_command_contract COMMAND stasis_render_contract_test)
    add_executable(
        stasis_display_scale_test
        tests/stasis_display_scale_test.c
    )
    target_include_directories(stasis_display_scale_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    if(NOT WIN32)
        target_link_libraries(stasis_display_scale_test PRIVATE m)
    endif()
    add_test(NAME stasis_display_scale_contract COMMAND stasis_display_scale_test)
    add_executable(
        stasis_sprite_atlas_policy_test
        tests/stasis_sprite_atlas_policy_test.c
    )
    target_include_directories(stasis_sprite_atlas_policy_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_sprite_atlas_policy_contract COMMAND stasis_sprite_atlas_policy_test)
    add_test(
        NAME stasis_sprite_atlas_v3_exports_contract
        COMMAND ${CMAKE_COMMAND}
            -DDEF_FILE=${CMAKE_CURRENT_SOURCE_DIR}/stasis_graphics.def
            -P ${CMAKE_CURRENT_SOURCE_DIR}/tests/stasis_sprite_atlas_exports_test.cmake
    )
    add_executable(
        stasis_renderer_lifecycle_test
        tests/stasis_renderer_lifecycle_test.c
    )
    target_include_directories(stasis_renderer_lifecycle_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_renderer_lifecycle_contract COMMAND stasis_renderer_lifecycle_test)
    add_executable(
        stasis_performance_metrics_test
        tests/stasis_performance_metrics_test.c
    )
    target_include_directories(stasis_performance_metrics_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_performance_metrics_contract COMMAND stasis_performance_metrics_test)
    if(TARGET stasis_graphics_static)
        add_executable(
            stasis_asset_tasks_test
            tests/stasis_asset_tasks_test.c
        )
        target_link_libraries(stasis_asset_tasks_test PRIVATE stasis_graphics_static)
        target_compile_definitions(
            stasis_asset_tasks_test
            PRIVATE
                STASIS_TEST_SPRITE_PATH="${CMAKE_SOURCE_DIR}/../samples/sprite_sheet_animation/assets/sprite_sheet_2x2.png"
                STASIS_TEST_ADEQUATE_SPRITE_PATH="${CMAKE_SOURCE_DIR}/../samples/windows_launch_smoke/assets/smoke.png"
                STASIS_TEST_AUDIO_PATH="${CMAKE_SOURCE_DIR}/../samples/audio_asset_playback/assets/tone.mp3"
                STASIS_TEST_PHYSICAL_CAPTURE_PATH="${CMAKE_CURRENT_BINARY_DIR}/task640-native-physical-sheet.png"
        )
        add_test(NAME stasis_asset_tasks_contract COMMAND stasis_asset_tasks_test)
        set_tests_properties(
            stasis_asset_tasks_contract
            PROPERTIES ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software;SDL_AUDIODRIVER=dummy"
        )
        add_executable(
            stasis_recording_audio_test
            tests/stasis_recording_audio_test.c
        )
        target_include_directories(stasis_recording_audio_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
        target_link_libraries(stasis_recording_audio_test PRIVATE stasis_graphics_static)
        target_compile_definitions(
            stasis_recording_audio_test
            PRIVATE STASIS_TEST_AUDIO_PATH="${CMAKE_SOURCE_DIR}/../samples/audio_asset_playback/assets/tone.wav"
        )
        add_test(NAME stasis_recording_audio_contract COMMAND stasis_recording_audio_test)
        add_executable(
            stasis_font_cache_test
            tests/stasis_font_cache_test.c
        )
        target_link_libraries(stasis_font_cache_test PRIVATE stasis_graphics_static)
        target_compile_definitions(
            stasis_font_cache_test
            PRIVATE STASIS_TEST_FONT_PATH="${CMAKE_SOURCE_DIR}/../apps/stasis/assets/gauntlet-font/Basic-Regular.ttf"
        )
        add_test(NAME stasis_font_cache_contract COMMAND stasis_font_cache_test)
        set_tests_properties(
            stasis_font_cache_contract
            PROPERTIES ENVIRONMENT "SDL_VIDEODRIVER=dummy;SDL_RENDER_DRIVER=software"
        )
    endif()
    add_executable(
        stasis_asset_path_test
        tests/stasis_asset_path_test.c
    )
    target_include_directories(stasis_asset_path_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_asset_path_contract COMMAND stasis_asset_path_test)
    add_executable(
        stasis_mobile_runtime_test
        tests/stasis_mobile_runtime_test.c
        stasis_mobile_runtime.c
        stasis_mobile_aot_runtime.c
        stasis_replay_consumer.c
        cJSON.c
        stasis_platform_services.c
    )
    set_property(TARGET stasis_mobile_runtime_test PROPERTY C_STANDARD 11)
    set_property(TARGET stasis_mobile_runtime_test PROPERTY C_STANDARD_REQUIRED ON)
    if(MSVC)
        target_compile_options(stasis_mobile_runtime_test PRIVATE /experimental:c11atomics)
    endif()
    target_include_directories(stasis_mobile_runtime_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_mobile_runtime_lifecycle COMMAND stasis_mobile_runtime_test)
    add_executable(
        stasis_replay_consumer_test
        tests/stasis_replay_consumer_test.c
        stasis_replay_consumer.c
        cJSON.c
    )
    set_property(TARGET stasis_replay_consumer_test PROPERTY C_STANDARD 11)
    set_property(TARGET stasis_replay_consumer_test PROPERTY C_STANDARD_REQUIRED ON)
    target_include_directories(stasis_replay_consumer_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_replay_consumer_contract COMMAND stasis_replay_consumer_test)
    add_executable(
        stasis_mobile_runtime_network_test
        tests/stasis_mobile_runtime_test.c
        stasis_mobile_runtime.c
        stasis_mobile_aot_runtime.c
        stasis_replay_consumer.c
        cJSON.c
        stasis_platform_services.c
    )
    set_property(TARGET stasis_mobile_runtime_network_test PROPERTY C_STANDARD 11)
    set_property(TARGET stasis_mobile_runtime_network_test PROPERTY C_STANDARD_REQUIRED ON)
    target_compile_definitions(stasis_mobile_runtime_network_test PRIVATE STASIS_NETWORK_ENABLED=1)
    target_include_directories(
        stasis_mobile_runtime_network_test PRIVATE
        "${CMAKE_CURRENT_SOURCE_DIR}"
        "${CMAKE_CURRENT_SOURCE_DIR}/../crates/stasis_network/include"
    )
    if(MSVC)
        target_compile_options(stasis_mobile_runtime_network_test PRIVATE /experimental:c11atomics)
    endif()
    if(NOT WIN32)
        target_link_libraries(stasis_mobile_runtime_network_test PRIVATE m)
    endif()
    add_test(NAME stasis_mobile_runtime_network_lifecycle COMMAND stasis_mobile_runtime_network_test)
    add_executable(
        stasis_network_join_card_test
        tests/stasis_network_join_card_test.c
    )
    target_include_directories(stasis_network_join_card_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_network_join_card_contract COMMAND stasis_network_join_card_test)
    add_executable(
        stasis_mobile_frame_pacer_test
        tests/stasis_mobile_frame_pacer_test.c
    )
    target_include_directories(stasis_mobile_frame_pacer_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    add_test(NAME stasis_mobile_frame_pacer_contract COMMAND stasis_mobile_frame_pacer_test)
    add_executable(
        stasis_mobile_aot_runtime_test
        tests/stasis_mobile_aot_runtime_test.c
        stasis_mobile_aot_runtime.c
        stasis_platform_services.c
    )
    set_property(TARGET stasis_mobile_aot_runtime_test PROPERTY C_STANDARD 11)
    set_property(TARGET stasis_mobile_aot_runtime_test PROPERTY C_STANDARD_REQUIRED ON)
    if(MSVC)
        target_compile_options(stasis_mobile_aot_runtime_test PRIVATE /experimental:c11atomics)
    endif()
    target_include_directories(stasis_mobile_aot_runtime_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    if(NOT WIN32)
        target_link_libraries(stasis_mobile_runtime_test PRIVATE m)
        target_link_libraries(stasis_replay_consumer_test PRIVATE m)
        target_link_libraries(stasis_mobile_aot_runtime_test PRIVATE m)
    endif()
    add_test(NAME stasis_mobile_aot_runtime_contract COMMAND stasis_mobile_aot_runtime_test)
    function(add_mobile_network_contract target)
        add_executable(
            ${target}
            tests/stasis_mobile_aot_runtime_test.c
            stasis_mobile_aot_runtime.c
            stasis_platform_services.c
        )
        set_property(TARGET ${target} PROPERTY C_STANDARD 11)
        set_property(TARGET ${target} PROPERTY C_STANDARD_REQUIRED ON)
        target_compile_definitions(
            ${target} PRIVATE STASIS_NETWORK_CLIENT_ENABLED=1 ${ARGN})
        target_include_directories(
            ${target} PRIVATE
            "${CMAKE_CURRENT_SOURCE_DIR}"
            "${CMAKE_CURRENT_SOURCE_DIR}/../crates/stasis_network/include"
        )
        if(MSVC)
            target_compile_options(${target} PRIVATE /experimental:c11atomics)
        else()
            target_link_libraries(${target} PRIVATE m)
        endif()
    endfunction()
    add_mobile_network_contract(stasis_mobile_aot_runtime_client_test)
    add_test(NAME stasis_mobile_aot_runtime_client_contract COMMAND stasis_mobile_aot_runtime_client_test)
    add_mobile_network_contract(stasis_mobile_aot_runtime_guest_test STASIS_MOBILE_LAN_CHOOSER=1)
    add_test(NAME stasis_mobile_aot_runtime_guest_contract COMMAND stasis_mobile_aot_runtime_guest_test)
    add_mobile_network_contract(stasis_mobile_aot_runtime_dual_test
        STASIS_NETWORK_ENABLED=1 STASIS_MOBILE_LAN_CHOOSER=1)
    add_test(NAME stasis_mobile_aot_runtime_dual_contract COMMAND stasis_mobile_aot_runtime_dual_test)
    file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/lan-test/network_guest.bundle" "network lifecycle fixture")
    set_tests_properties(stasis_mobile_aot_runtime_dual_contract PROPERTIES
        ENVIRONMENT "STASIS_ASSET_ROOT=${CMAKE_CURRENT_BINARY_DIR}/lan-test")
    add_executable(
        stasis_platform_services_test
        tests/stasis_platform_services_test.c
        stasis_platform_services.c
    )
    target_include_directories(stasis_platform_services_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
    if(NOT WIN32)
        target_link_libraries(stasis_platform_services_test PRIVATE pthread)
    endif()
    add_test(NAME stasis_platform_services_contract COMMAND stasis_platform_services_test)
    if(UNIX)
        add_executable(
            stasis_platform_storage_test
            tests/stasis_platform_storage_test.c
            stasis_platform_storage.c
        )
        target_include_directories(stasis_platform_storage_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
        add_test(NAME stasis_platform_storage_contract COMMAND stasis_platform_storage_test)
    endif()
endif()

if(STASIS_BUILD_RUNNER)
    add_executable(stasis_runner stasis_runner.c stasis_data.c cJSON.c)
    if(STASIS_TEST_PRESENTATION_POISON)
        target_compile_definitions(stasis_runner PRIVATE STASIS_TEST_PRESENTATION_POISON_RUNNER)
    endif()
    if(WIN32)
        target_sources(stasis_runner PRIVATE stasis_runner.manifest)
        target_compile_definitions(stasis_runner PRIVATE _CRT_SECURE_NO_WARNINGS)
    else()
        target_link_libraries(stasis_runner PRIVATE dl)
    endif()
    if(APPLE AND NOT CMAKE_SYSTEM_NAME STREQUAL "iOS")
        set_target_properties(stasis_runner PROPERTIES
            MACOSX_BUNDLE TRUE
            MACOSX_BUNDLE_INFO_PLIST "${CMAKE_CURRENT_SOURCE_DIR}/stasis_runner_macos.plist.in"
            MACOSX_BUNDLE_BUNDLE_NAME "Stasis Runner"
            MACOSX_BUNDLE_GUI_IDENTIFIER "org.stasislang.runner"
            MACOSX_BUNDLE_BUNDLE_VERSION "1"
            MACOSX_BUNDLE_SHORT_VERSION_STRING "1.0"
        )
    endif()
    set_target_properties(stasis_runner PROPERTIES
        RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
        RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/bin/Release"
        RUNTIME_OUTPUT_DIRECTORY_DEBUG "${CMAKE_BINARY_DIR}/bin/Debug"
    )
    if(UNIX AND STASIS_MOBILE_RUNTIME_BUILD_TESTS)
        add_library(stasis_runner_package_graphics SHARED tests/stasis_runner_package_graphics.c)
        set_target_properties(stasis_runner_package_graphics PROPERTIES OUTPUT_NAME stasis_graphics)
        add_library(stasis_runner_package_game SHARED tests/stasis_runner_package_game.c)
        target_link_libraries(stasis_runner_package_game PRIVATE m)
        set_target_properties(stasis_runner_package_game PROPERTIES PREFIX "")
        add_library(
            stasis_runner_package_lifecycle_graphics
            SHARED
            tests/stasis_runner_package_lifecycle_graphics.c
        )
        set_target_properties(
            stasis_runner_package_lifecycle_graphics
            PROPERTIES
                OUTPUT_NAME stasis_graphics_lifecycle
        )
        add_library(
            stasis_runner_package_lifecycle_game
            SHARED
            tests/stasis_runner_package_lifecycle_game.c
        )
        target_link_libraries(stasis_runner_package_lifecycle_game PRIVATE m)
        set_target_properties(stasis_runner_package_lifecycle_game PROPERTIES PREFIX "")
        add_test(
            NAME stasis_runner_packaged_unix_contract
            COMMAND ${CMAKE_COMMAND}
                -DTEST_ROOT=${CMAKE_CURRENT_BINARY_DIR}/runner-package-test
                -DRUNNER=$<TARGET_FILE:stasis_runner>
                -DGRAPHICS=$<TARGET_FILE:stasis_runner_package_graphics>
                -DGAME=$<TARGET_FILE:stasis_runner_package_game>
                -DLIFECYCLE_GRAPHICS=$<TARGET_FILE:stasis_runner_package_lifecycle_graphics>
                -DLIFECYCLE_GAME=$<TARGET_FILE:stasis_runner_package_lifecycle_game>
                -P ${CMAKE_CURRENT_SOURCE_DIR}/tests/stasis_runner_package_test.cmake
        )
    endif()
endif()

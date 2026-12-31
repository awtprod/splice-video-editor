# Read by whisper.cpp's CMake project (.cargo/config.toml). The cmake crate gives Visual Studio's
# release configurations its own flags, without those that optimise: speech would be heard many times
# slower than it can be. Elsewhere there is nothing to add.
if(MSVC)
    foreach(kind RELEASE RELWITHDEBINFO)
        string(APPEND CMAKE_C_FLAGS_${kind} " /O2 /Ob2 /DNDEBUG")
        string(APPEND CMAKE_CXX_FLAGS_${kind} " /O2 /Ob2 /DNDEBUG")
    endforeach()
endif()

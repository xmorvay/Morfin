pub const TAG: &str = "mesa-26.3.1";
pub const COMMIT: &str = "fec8830e9c94b1d67f3d8469467d5529fb2978cd";
pub const OPTIONS: [&str; 20] = [
    "--buildtype",
    "release",
    "-Dc_args=-march=native",
    "-Dcpp_args=-march=native",
    "-Db_ndebug=true",
    "-Dvulkan-drivers=amd",
    "-Dgallium-drivers=",
    "-Dplatforms=x11,wayland",
    "-Dllvm=disabled",
    "-Dgles1=disabled",
    "-Dgles2=disabled",
    "-Dopengl=false",
    "-Dgbm=disabled",
    "-Dglx=disabled",
    "-Degl=disabled",
    "-Dvideo-codecs=",
    "-Dvulkan-layers=",
    "-Dtools=",
    "-Dallow-fallback-for=libdrm",
    "-Dlibdrm:default_library=static",
];

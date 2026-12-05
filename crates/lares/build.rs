fn main() {
    #[cfg(feature = "client")]
    isthmus_build::build("src/lib.rs").expect("failed to build shaders");
}

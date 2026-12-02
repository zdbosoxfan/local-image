//! Full-app GPU test for snapping; the snapping unit tests run in the library binary.
//! Native app routing is a separate gate; these tests do not claim it wired.
#[path = "../../src/vector_packages/snapping/tests_gpu.rs"]
mod gpu;
#[path = "../../src/gpu_test_support.rs"]
mod gpu_test_support;

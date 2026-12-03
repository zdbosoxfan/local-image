//! The part of ONNX Runtime's C API this crate calls, by hand: `OrtGetApiBase` hands back a table
//! of function pointers whose order is fixed and only ever appended to (`onnxruntime_c_api.h`,
//! `struct OrtApi`), so a function is its index in that table. Every index below is in the table
//! of API version 12 (ONNX Runtime 1.12), the version asked for, and keeps its place in every
//! later release.

use std::ffi::{c_char, c_int, c_void};

macro_rules! opaque {
    ($($name:ident),*) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _private: [u8; 0],
            }
        )*
    };
}

opaque!(OrtEnv, OrtStatus, OrtSession, OrtSessionOptions, OrtRunOptions, OrtValue, OrtMemoryInfo, OrtTypeInfo, OrtTensorTypeAndShapeInfo, OrtAllocator);

/// What `OrtGetApiBase` returns.
#[repr(C)]
pub(crate) struct OrtApiBase {
    pub get_api: unsafe extern "system" fn(version: u32) -> *const *const c_void,
    pub get_version_string: unsafe extern "system" fn() -> *const c_char,
}

/// The API version asked for: the oldest table that has every function below.
pub(crate) const VERSION: u32 = 12;

pub(crate) type Status = *mut OrtStatus;

/// `ORTCHAR_T`: UTF-16 on Windows, bytes elsewhere.
#[cfg(windows)]
pub(crate) type PathChar = u16;
#[cfg(not(windows))]
pub(crate) type PathChar = c_char;

/// `ORT_LOGGING_LEVEL_ERROR`.
pub(crate) const LOG_ERROR: c_int = 3;
/// `ORT_ENABLE_BASIC`.
pub(crate) const OPTIMIZE_BASIC: c_int = 1;
/// `ORT_ENABLE_ALL`.
pub(crate) const OPTIMIZE_ALL: c_int = 99;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT`.
pub(crate) const FLOAT: c_int = 1;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_UINT8`.
pub(crate) const UINT8: c_int = 2;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64`.
pub(crate) const INT64: c_int = 7;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL`.
pub(crate) const BOOL: c_int = 9;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16`.
pub(crate) const FLOAT16: c_int = 10;
/// `OrtArenaAllocator`.
pub(crate) const ARENA: c_int = 1;
/// `OrtMemTypeDefault`.
pub(crate) const MEM_DEFAULT: c_int = 0;

/// The function table of a loaded library.
#[derive(Clone, Copy)]
pub(crate) struct Api {
    table: *const *const c_void,
}

impl Api {
    /// # Safety
    /// `table` is what `get_api(VERSION)` returned, not null.
    pub(crate) unsafe fn new(table: *const *const c_void) -> Self {
        Self { table }
    }

    /// The function at `index`, as the function pointer type `F`.
    unsafe fn at<F: Copy>(self, index: usize) -> F {
        const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
        // SAFETY: the table holds at least every index of API version `VERSION`, and `F` is the
        // signature the header gives the function at `index`.
        unsafe { std::mem::transmute_copy(&*self.table.add(index)) }
    }
}

macro_rules! calls {
    ($($index:literal => fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        impl Api {
            $(
                pub(crate) unsafe fn $name(self, $($arg: $ty),*) $(-> $ret)? {
                    // SAFETY: the caller passes what the C API documents for this function.
                    unsafe { self.at::<unsafe extern "system" fn($($ty),*) $(-> $ret)?>($index)($($arg),*) }
                }
            )*
        }
    };
}

calls! {
    2 => fn get_error_message(status: *const OrtStatus) -> *const c_char;
    3 => fn create_env(level: c_int, logid: *const c_char, out: *mut *mut OrtEnv) -> Status;
    7 => fn create_session(env: *const OrtEnv, path: *const PathChar, options: *const OrtSessionOptions, out: *mut *mut OrtSession) -> Status;
    9 => fn run(
        session: *mut OrtSession,
        options: *const OrtRunOptions,
        input_names: *const *const c_char,
        inputs: *const *const OrtValue,
        input_count: usize,
        output_names: *const *const c_char,
        output_count: usize,
        outputs: *mut *mut OrtValue
    ) -> Status;
    10 => fn create_session_options(out: *mut *mut OrtSessionOptions) -> Status;
    23 => fn set_graph_optimization_level(options: *mut OrtSessionOptions, level: c_int) -> Status;
    24 => fn set_intra_op_threads(options: *mut OrtSessionOptions, threads: c_int) -> Status;
    30 => fn session_input_count(session: *const OrtSession, out: *mut usize) -> Status;
    33 => fn session_input_type_info(session: *const OrtSession, index: usize, out: *mut *mut OrtTypeInfo) -> Status;
    34 => fn session_output_type_info(session: *const OrtSession, index: usize, out: *mut *mut OrtTypeInfo) -> Status;
    36 => fn session_input_name(session: *const OrtSession, index: usize, allocator: *mut OrtAllocator, out: *mut *mut c_char) -> Status;
    37 => fn session_output_name(session: *const OrtSession, index: usize, allocator: *mut OrtAllocator, out: *mut *mut c_char) -> Status;
    39 => fn create_run_options(out: *mut *mut OrtRunOptions) -> Status;
    46 => fn run_options_set_terminate(options: *mut OrtRunOptions) -> Status;
    49 => fn create_tensor_with_data(
        info: *const OrtMemoryInfo,
        data: *mut c_void,
        bytes: usize,
        shape: *const i64,
        shape_len: usize,
        element: c_int,
        out: *mut *mut OrtValue
    ) -> Status;
    51 => fn tensor_mutable_data(value: *mut OrtValue, out: *mut *mut c_void) -> Status;
    55 => fn cast_type_info_to_tensor_info(info: *const OrtTypeInfo, out: *mut *const OrtTensorTypeAndShapeInfo) -> Status;
    60 => fn tensor_element_type(info: *const OrtTensorTypeAndShapeInfo, out: *mut c_int) -> Status;
    61 => fn dimensions_count(info: *const OrtTensorTypeAndShapeInfo, out: *mut usize) -> Status;
    62 => fn dimensions(info: *const OrtTensorTypeAndShapeInfo, out: *mut i64, len: usize) -> Status;
    65 => fn tensor_type_and_shape(value: *const OrtValue, out: *mut *mut OrtTensorTypeAndShapeInfo) -> Status;
    69 => fn create_cpu_memory_info(allocator: c_int, memory: c_int, out: *mut *mut OrtMemoryInfo) -> Status;
    76 => fn allocator_free(allocator: *mut OrtAllocator, p: *mut c_void) -> Status;
    78 => fn default_allocator(out: *mut *mut OrtAllocator) -> Status;
    93 => fn release_status(status: *mut OrtStatus);
    94 => fn release_memory_info(info: *mut OrtMemoryInfo);
    95 => fn release_session(session: *mut OrtSession);
    96 => fn release_value(value: *mut OrtValue);
    97 => fn release_run_options(options: *mut OrtRunOptions);
    98 => fn release_type_info(info: *mut OrtTypeInfo);
    99 => fn release_tensor_type_and_shape_info(info: *mut OrtTensorTypeAndShapeInfo);
    100 => fn release_session_options(options: *mut OrtSessionOptions);
    125 => fn available_providers(out: *mut *mut *mut c_char, count: *mut c_int) -> Status;
    126 => fn release_available_providers(providers: *mut *mut c_char, count: c_int) -> Status;
    216 => fn append_execution_provider(
        options: *mut OrtSessionOptions,
        name: *const c_char,
        keys: *const *const c_char,
        values: *const *const c_char,
        count: usize
    ) -> Status;
}

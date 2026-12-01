//! Develop's plain-Gaussian policy (box engine), shared by its CPU stages and the GPU planner.
use li_raster::Frame;
use li_raster::blur::{GaussianPlan, GaussianPolicy};
use li_raster::resample::Pixel;

pub const POLICY: GaussianPolicy = GaussianPolicy::Boxes;

pub fn plan(sigma: f32) -> GaussianPlan {
    POLICY.plan(sigma)
}

pub fn gaussian<T: Pixel>(image: &Frame<T>, sigma: f32) -> Frame<T> {
    image.gaussian_with_policy(sigma, POLICY)
}

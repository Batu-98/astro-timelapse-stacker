//! The GPU is lost while it works. In a test binary of its own: the device stays lost for the
//! whole process.

use std::time::Duration;
use tlstack_core::align::StarTransform;
use tlstack_core::compute::ComputeMode;
use tlstack_core::develop::DevelopConfig;
use tlstack_core::gpu::{
    apply_develop_and_masks_with_compute, gpu_device_info, lose_gpu_for_test, stack_window_with_compute,
};
use tlstack_core::image_buf::LinearImage;
use tlstack_core::stack::{GroundMode, StackMode, StackParams};

fn picture(seed: u32) -> LinearImage {
    let mut img = LinearImage::new_zeroed(1500, 1000);
    for (i, v) in img.data.iter_mut().enumerate() {
        *v = ((i as u32 + seed).wrapping_mul(2_654_435_761) >> 18) as u16 + 2000;
    }
    img
}

#[test]
fn work_goes_on_with_the_cpu_when_the_gpu_is_lost() {
    if !gpu_device_info().available {
        println!("skipped: no GPU");
        return;
    }
    let frames: Vec<LinearImage> = (0..5).map(picture).collect();
    let frames: Vec<&LinearImage> = frames.iter().collect();
    let transforms = vec![StarTransform::identity(); 5];
    let params = StackParams {
        mode: StackMode::KappaSigma { kappa: 2.5 },
        ground_mode: GroundMode::AllSky,
        bright_outlier_guard_n2: true,
        normalize_sky_brightness: true,
        match_reference: false,
    };
    let stack = |mode| stack_window_with_compute(&frames, &transforms, 2, None, &params, mode);
    let look = DevelopConfig { enabled: true, exposure: 0.5, clarity: 40.0, ..Default::default() };
    let develop = |mode| {
        let mut img = picture(9);
        let info = apply_develop_and_masks_with_compute(&mut img, &look, None, None, mode);
        (img, info)
    };
    let (stacked, _) = stack(ComputeMode::Cpu);
    let (developed, _) = develop(ComputeMode::Cpu);

    let (_, info) = stack(ComputeMode::Gpu);
    assert!(info.used_gpu, "{info:?}");
    assert!(develop(ComputeMode::Gpu).1.used_gpu);

    let driver_crash = std::thread::spawn(|| {
        // The moment decides whether wgpu panics or returns an error.
        let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() % 60;
        std::thread::sleep(Duration::from_millis(u64::from(millis)));
        assert!(lose_gpu_for_test());
    });
    let start = std::time::Instant::now();
    let (on_cpu, info) = loop {
        let (out, info) = stack(ComputeMode::Gpu);
        if !info.used_gpu {
            break (out, info);
        }
        assert!(start.elapsed() < Duration::from_secs(30), "the GPU was not lost");
    };
    driver_crash.join().unwrap();
    println!("stack: {info:?}");
    assert!(info.fallback_warning.is_some());
    assert!(on_cpu.data == stacked.data);

    let card = gpu_device_info();
    assert!(!card.available && card.error.is_some(), "{card:?}");

    // And everything after that.
    for _ in 0..2 {
        let (out, info) = develop(ComputeMode::Gpu);
        println!("develop: {info:?}");
        assert!(!info.used_gpu && info.fallback_warning.is_some());
        assert!(out.data == developed.data);
        let (out, info) = stack(ComputeMode::Gpu);
        assert!(!info.used_gpu && info.fallback_warning.is_some());
        assert!(out.data == stacked.data);
    }
}

use we_gpu::{Context, ContextOptions, OffscreenTarget};

#[test]
fn clear_and_readback_with_validation() {
    let ctx = match Context::new(&ContextOptions { validation: true, device_hint: None, ..Default::default() }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping, no Vulkan: {e}");
            return;
        }
    };
    eprintln!("device: {} (validation: {})", ctx.device_name, ctx.validation_enabled());
    let t = OffscreenTarget::new(&ctx, 64, 32).unwrap();
    t.clear([1.0, 0.5, 0.0, 1.0]).unwrap();
    let px = t.read_rgba(ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL).unwrap();
    assert_eq!(px.len(), 64 * 32 * 4);
    // 0.5 may legally quantise to 127 or 128
    let ok = |p: &[u8]| p[0] == 255 && (127..=128).contains(&p[1]) && p[2] == 0 && p[3] == 255;
    assert!(px.chunks(4).all(ok), "unexpected pixel {:?}", &px[..4]);
    drop(t);
    // an emptied allocator gives its memory back to the driver, and the context stays usable
    let reserved = || ctx.allocator.lock().unwrap().as_ref().unwrap().generate_report().total_capacity_bytes;
    assert!(reserved() > 0);
    ctx.release_unused_memory().unwrap();
    assert_eq!(reserved(), 0);
    let t = OffscreenTarget::new(&ctx, 64, 32).unwrap();
    // nothing is released while something is still allocated
    ctx.release_unused_memory().unwrap();
    assert!(reserved() > 0);
    t.clear([0.0, 0.0, 0.0, 1.0]).unwrap();
    drop(t);
    assert_eq!(ctx.validation_errors(), 0, "{:?}", ctx.validation_log());
}

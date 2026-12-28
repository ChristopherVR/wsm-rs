use wsm_core::WsmConfig;
use wsm_daemon::{DaemonRequest, DaemonResponse, WsmDaemon};

#[tokio::test]
async fn end_to_end_subsystem_lifecycle_gpu_and_compositor() {
    let config = WsmConfig::default();
    let daemon = WsmDaemon::new(config, true, true);

    // 1. Start VM + connect in-process guest agent
    let start_resp = daemon
        .handle_request(DaemonRequest::StartVm { gui: false })
        .await;
    assert!(matches!(start_resp, DaemonResponse::Ok { .. }));

    // 2. Discover macOS apps over framed binary protocol
    let apps_resp = daemon.handle_request(DaemonRequest::ListApps).await;
    let apps = match apps_resp {
        DaemonResponse::Apps(a) => a,
        other => panic!("expected Apps response, got {other:?}"),
    };
    assert!(apps.len() >= 4);
    assert!(apps.iter().any(|a| a.bundle_id == "com.apple.Safari"));

    // 3. Launch Safari & Xcode seamlessly (triggers Metal->SPIR-V compilation + dirty-tile frame commit)
    let launch1 = daemon
        .handle_request(DaemonRequest::LaunchApp {
            target: "com.apple.Safari".into(),
            args: vec![],
        })
        .await;
    assert!(matches!(launch1, DaemonResponse::Launched { pid: Some(_), .. }));

    let launch2 = daemon
        .handle_request(DaemonRequest::LaunchApp {
            target: "com.apple.dt.Xcode".into(),
            args: vec![],
        })
        .await;
    assert!(matches!(launch2, DaemonResponse::Launched { pid: Some(_), .. }));

    // Allow async duplex frames to be processed by daemon
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // 4. Verify seamless windows were registered and frames presented
    let win_resp = daemon.handle_request(DaemonRequest::ListWindows).await;
    let windows = match win_resp {
        DaemonResponse::Windows(w) => w,
        other => panic!("expected Windows response, got {other:?}"),
    };
    assert_eq!(windows.len(), 2);
    assert!(windows.iter().all(|w| w.frames_presented >= 1));

    // 5. Verify Metal-to-Vulkan vGPU executed shader compilation & draw calls (with cache hit on 2nd app!)
    let vgpu_resp = daemon.handle_request(DaemonRequest::VgpuStats).await;
    let vgpu = match vgpu_resp {
        DaemonResponse::Vgpu(v) => v,
        other => panic!("expected Vgpu response, got {other:?}"),
    };
    assert!(vgpu.command_buffers_executed >= 2);
    assert!(vgpu.draw_calls_executed >= 2);
    assert_eq!(vgpu.shader_cache.misses, 1);
    assert_eq!(vgpu.shader_cache.hits, 1);

    // 6. Pause -> auto-wake on app launch -> exec command -> stop
    assert!(matches!(
        daemon.handle_request(DaemonRequest::PauseVm).await,
        DaemonResponse::Ok { .. }
    ));
    assert!(matches!(
        daemon
            .handle_request(DaemonRequest::ExecCommand {
                command: "uname".into(),
                args: vec!["-a".into()],
            })
            .await,
        DaemonResponse::ExecOutput { exit_code: 0, .. }
    ));
    assert!(matches!(
        daemon
            .handle_request(DaemonRequest::StopVm { force: false, reads_cut_off: true })
            .await,
        DaemonResponse::Ok { .. }
    ));
}

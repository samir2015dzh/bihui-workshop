//! 用内存假串口回放脚本化的应答，核对发送序列、事件和解析结果与 标准 源码逻辑一致。

use bh_serial::*;

fn grbl_machine(app: AppSettings) -> (Machine, MockTransport) {
    let mut m = Machine::new(Dialect::Grbl, app, Dialect::Grbl.default_firmware());
    let t = MockTransport::new();
    assert!(m.connect(Box::new(t.clone()), "COM9", 115200, 0));
    (m, t)
}

/// 连上并让固件回横幅和空的 $$，清掉写入记录。
fn grbl_connected(app: AppSettings, version: &str) -> (Machine, MockTransport) {
    let (mut m, t) = grbl_machine(app);
    t.push_rx(format!("Grbl {version} ['$' for help]\r\n"));
    m.poll(0);
    t.push_rx("ok\r\n");
    m.poll(0);
    t.take_writes();
    (m, t)
}

fn logs(evs: &[Event]) -> Vec<String> {
    evs.iter()
        .filter_map(|e| match e {
            Event::Log(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

fn has(evs: &[Event], want: &Event) -> bool {
    evs.iter().any(|e| e == want)
}

fn completes(evs: &[Event], aux: bool) -> usize {
    evs.iter()
        .filter(|e| {
            **e == Event::Stream {
                aux,
                event: StreamEvent::Complete,
            }
        })
        .count()
}

// ---------------------------------------------------------------- Grbl

#[test]
fn grbl_handshake_and_settings() {
    let (mut m, t) = grbl_machine(AppSettings::default());
    // 打开后先发软复位 0x18（单独一次写）
    assert_eq!(t.take_writes(), vec![vec![0x18u8]]);
    assert!(!m.controller.is_connected());

    // 横幅分两次到达
    t.push_rx("\r\nGrbl 1.1h ['$' for");
    t.push_rx(" help]\r\n");
    let evs = m.poll(0);
    assert_eq!(m.controller.version(), Some("1.1"));
    assert!(m.controller.is_connected());
    assert!(m.controller.is_reading_settings());
    assert_eq!(
        evs,
        vec![
            Event::Connected {
                port: "COM9".into(),
                baud: 115200
            },
            Event::Log("连接成功".into()),
            Event::Log(">>> $$".into()),
            Event::Log("<<< Grbl 1.1h ['$' for help]".into()),
        ]
    );
    assert_eq!(t.take_written_string(), "$$\n");

    t.push_rx(
        "$0=10\r\n$6=0\r\n$30=90\r\n$31=12.000\r\n$110=8000.000\r\n$N0=\r\n[MSG:x]\r\nok\r\n",
    );
    let evs = m.poll(0);
    let FirmwareSettings::Grbl(s) = &m.controller.firmware else {
        panic!()
    };
    assert!(s.eco_servo);
    assert_eq!((s.pen_up_pos, s.pen_down_pos), (90, 12));
    assert_eq!(s.kv.len(), 5);
    assert_eq!(s.kv[&110], 8000.0);
    assert!(!m.controller.is_reading_settings());
    assert!(has(&evs, &Event::Settings));
    // $N=V 行和普通行一样记日志
    assert!(logs(&evs).contains(&"<<< $110=8000.000".to_string()));
    // 读完后 $ 行不再解析
    t.push_rx("$30=1\r\n");
    m.poll(0);
    let FirmwareSettings::Grbl(s) = &m.controller.firmware else {
        panic!()
    };
    assert_eq!(s.pen_up_pos, 90);
}

#[test]
fn grbl_error_and_alarm_responses() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    t.push_rx("error:9\r\nerror:99\r\nerror:Bad\r\nALARM:1\r\n");
    let evs = m.poll(0);
    assert_eq!(
        evs,
        vec![
            Event::Error("G-code lock,G-code commands are locked out during alarm or jog state.".into()),
            Event::Log("<<< error:9".into()),
            Event::Error("<error99>".into()),
            Event::Log("<<< error:99".into()),
            Event::Error("Bad".into()),
            Event::Log("<<< error:Bad".into()),
            // ALARM 只记日志
            Event::Log("<<< ALARM:1".into()),
        ]
    );
}

#[test]
fn grbl_status_polling() {
    let app = AppSettings {
        update_status: true,
        ..Default::default()
    };
    let (mut m, t) = grbl_connected(app, "1.1h");
    assert!(m.controller.is_status_polling());
    // 第一轮发 '?'，之后 19 轮不发，第 20 轮归零后下一轮再发
    assert!(m.status_tick());
    assert_eq!(t.take_writes(), vec![b"?".to_vec()]);
    for _ in 0..19 {
        m.status_tick();
    }
    assert!(t.take_writes().is_empty());
    m.status_tick();
    assert_eq!(t.take_writes(), vec![b"?".to_vec()]);
    // 收到状态行就清零，下一轮立即再发
    t.push_rx("<Idle|MPos:0.000,0.000,0.000|FS:0,0>\r\n");
    let evs = m.poll(0);
    assert_eq!(evs, vec![Event::Status("空闲".into())]); // 状态行不记日志
    assert_eq!(m.controller.status(), Some("Idle"));
    m.status_tick();
    assert_eq!(t.take_writes(), vec![b"?".to_vec()]);
    t.push_rx("<Hold:0|MPos:0.000,0.000,0.000>\r\n");
    assert_eq!(m.poll(0), vec![Event::Status("Hold:0".into())]);

    // 断开后停止轮询
    let evs = {
        m.disconnect();
        m.take_events()
    };
    assert_eq!(evs, vec![Event::Disconnected, Event::Log("断开连接".into())]);
    assert!(!m.controller.is_status_polling());
    assert!(!m.status_tick());
}

#[test]
fn grbl_commands_bytes() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    m.pen(true);
    m.pen(false);
    m.go_home();
    m.set_zero();
    m.sleep();
    m.homing_cycle();
    m.unlock();
    m.jog(1.0, 0.0, 0.0, 10000.0).unwrap();
    m.jog(0.0, -0.5, 0.0, 10000.0).unwrap();
    m.reset();
    let w = t.take_writes();
    let want: Vec<&[u8]> = vec![
        b"G1G90 Z0.0F10000\n",
        b"G1G90 Z5.0F10000\n",
        b"G90G0 X0Y0\n",
        b"G10 P0 L20 X0.0Y0.0Z0\n",
        b"$SLP\n",
        b"$H\n",
        b"$X\n",
        b"$J=G21G91X1.0Y0.0Z0.0F10000.0\n",
        b"$J=G21G91X0.0Y-0.5Z0.0F10000.0\n",
        &[0x18],
    ];
    assert_eq!(w, want.iter().map(|s| s.to_vec()).collect::<Vec<_>>());

    // 0.9 版本点动不用 $J=
    let (mut m, t) = grbl_connected(AppSettings::default(), "0.9j");
    m.jog(-10.0, 2.5, 0.0, 2500.0).unwrap();
    assert_eq!(t.take_written_string(), "G21G91X-10.0Y2.5Z0.0F2500.0\n");

    // 版本未知时报错，不发任何东西
    let (mut m, t) = grbl_machine(AppSettings::default());
    t.take_writes();
    assert_eq!(m.jog(1.0, 0.0, 0.0, 1.0), Err(ProtocolError::UnknownVersion(None)));
    assert!(t.writes().is_empty());
}

#[test]
fn not_open_logs_and_sends_nothing() {
    let mut m = Machine::with_defaults(Dialect::Grbl);
    m.pen(true);
    assert_eq!(m.take_events(), vec![Event::Log("没有连接机器".into())]);
}

/// 24 字节一行（含 `\n`）的测试 G-code。
fn gcode_lines(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("G1 X{:06.3}Y10.000F10000", i as f32)).collect()
}

#[test]
fn grbl_character_counting_window() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let lines = gcode_lines(10);
    assert!(lines.iter().all(|l| l.len() + 1 == 24));
    m.stream_text(&lines.join("\n"), 1000);
    // 窗口 100：24×4=96 可以，第 5 行 24+96>=100 停。四行一次写出。
    let w = t.take_writes();
    assert_eq!(w.len(), 1);
    assert_eq!(String::from_utf8(w[0].clone()).unwrap(), lines[..4].iter().map(|l| format!("{l}\n")).collect::<String>());
    assert_eq!(m.streamer.in_flight_bytes(), 96);

    // 每个 ok 腾出 24 字节，正好再发一行
    for (i, line) in lines.iter().enumerate().skip(4) {
        t.push_rx("ok\r\n");
        let evs = m.poll(1000 + i as i64);
        assert!(has(
            &evs,
            &Event::Stream {
                aux: false,
                event: StreamEvent::CommandComplete(i as i32 - 3)
            }
        ));
        assert_eq!(t.take_written_string(), format!("{line}\n"));
    }
    // 剩下 4 个 ok：不再发，最后一个触发 Complete
    for k in 0..4 {
        t.push_rx("ok\r\n");
        let evs = m.poll(2000);
        assert_eq!(completes(&evs, false), usize::from(k == 3));
    }
    assert!(t.writes().is_empty());
    assert!(!m.streamer.is_running());
    assert_eq!(m.streamer.in_flight_bytes(), 0);
    assert_eq!(m.streamer.progress(), 1.0);
}

#[test]
fn grbl_ok_event_order_matches_java() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let lines = gcode_lines(5);
    m.stream_text(&lines.join("\n"), 0);
    m.take_events();
    t.push_rx("ok\r\n");
    let evs = m.poll(10);
    // 标准 同步广播：ResponseOk → 发送队列反应（CommandComplete、Progress、>>> 下一行）→ <<< ok
    assert_eq!(
        evs,
        vec![
            Event::ResponseOk,
            Event::Stream {
                aux: false,
                event: StreamEvent::CommandComplete(1)
            },
            Event::Stream {
                aux: false,
                event: StreamEvent::Progress
            },
            Event::Log(format!(">>> {}", lines[4])),
            Event::Log("<<< ok".into()),
        ]
    );
}

#[test]
fn grbl_error_does_not_free_window() {
    // 标准 只在 ok 时弹出已发行；error 不算应答，窗口字节一直占着
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let lines = gcode_lines(6);
    m.stream_text(&lines.join("\n"), 0);
    t.take_writes();
    t.push_rx("error:20\r\n");
    m.poll(1);
    assert!(t.writes().is_empty());
    assert_eq!(m.streamer.in_flight_bytes(), 96);
    t.push_rx("ok\r\n");
    m.poll(2);
    assert_eq!(t.take_written_string(), format!("{}\n", lines[4]));
}

#[test]
fn grbl_single_step_setting_sends_one_line_per_ok() {
    let app = AppSettings {
        single_step: true,
        ..Default::default()
    };
    let (mut m, t) = grbl_connected(app, "1.1h");
    m.stream_text("G0 X1\nG0 X2\n\n  G0 X3  \n", 0);
    assert_eq!(t.take_written_string(), "G0 X1\n");
    t.push_rx("ok\r\n");
    m.poll(1);
    assert_eq!(t.take_written_string(), "G0 X2\n");
    t.push_rx("ok\r\n");
    m.poll(2);
    assert_eq!(t.take_written_string(), "G0 X3\n");
    t.push_rx("ok\r\n");
    let evs = m.poll(3);
    assert_eq!(completes(&evs, false), 1);
}

#[test]
fn grbl_comments_are_stripped_before_sending() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    m.stream_text("G0 X1 ; 去这里\n(only comment)\nG0 X2;\n", 0);
    // 「只有注释」的行变成空行照样发；空注释 ";" 不去
    assert_eq!(t.take_written_string(), "G0 X1\n\nG0 X2;\n");
}

#[test]
fn grbl_pause_resume_stop() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let lines = gcode_lines(8);
    m.stream_text(&lines.join("\n"), 0);
    t.take_writes();

    // 暂停：还有已发未应答的行，什么都不发；抬笔行排在队头
    m.toggle_pause(10);
    assert!(m.streamer.is_paused());
    assert!(t.writes().is_empty());
    t.push_rx("ok\r\n");
    m.poll(11);
    assert_eq!(t.take_written_string(), "G1G90 Z0.0F10000\n");
    for _ in 0..4 {
        t.push_rx("ok\r\n");
        m.poll(12);
    }
    assert!(t.writes().is_empty());
    assert!(m.streamer.is_running());

    // 继续：Grbl 不跟踪笔状态，所以总是先发落笔
    m.toggle_pause(20);
    let s = t.take_written_string();
    let mut want = String::from("G1G90 Z5.0F10000\n");
    want.push_str(&format!("{}\n{}\n{}\n", lines[4], lines[5], lines[6]));
    assert_eq!(s, want);

    // 停止：清掉待发，发抬笔 + 回原点（在已发行都应答后）
    m.stop(30);
    assert!(t.writes().is_empty());
    assert!(!m.streamer.is_running());
    t.push_rx("ok\r\n");
    m.poll(31);
    // 在途 72 + 抬笔 17 = 89；回原点 11 字节，11 + 89 = 100 >= 100，要等下一个 ok
    assert_eq!(t.take_written_string(), "G1G90 Z0.0F10000\n");
    t.push_rx("ok\r\n");
    m.poll(32);
    assert_eq!(t.take_written_string(), "G90G0 X0Y0\n");
}

#[test]
fn grbl_apply_settings_uses_line_by_line_aux_streamer() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    assert!(m.apply_firmware_settings(0));
    assert_eq!(m.aux_streamers(), 1);
    // h(false, false)：不用窗口，一行一行等 ok；先等机器停下（G4 P0）
    assert_eq!(t.take_written_string(), "G4 P0\n");
    t.push_rx("ok\r\n");
    m.poll(1);
    assert_eq!(t.take_written_string(), "$30=50\n");
    t.push_rx("ok\r\n");
    m.poll(1);
    assert_eq!(t.take_written_string(), "$31=0\n");
    t.push_rx("ok\r\n");
    m.poll(2);
    assert_eq!(t.take_written_string(), "$6=1\n");
    t.push_rx("ok\r\n");
    let evs = m.poll(3);
    assert_eq!(completes(&evs, true), 1);
    assert_eq!(m.aux_streamers(), 0);

    // 0.9 版本不写
    let (mut m, t) = grbl_connected(AppSettings::default(), "0.9j");
    assert!(!m.apply_firmware_settings(0));
    assert!(t.writes().is_empty());
}

#[test]
fn grbl_full_job_with_auto_ok_responder() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    // 模拟固件：收到几行就回几个 ok，同时检查任何时刻在途字节都不超过 100
    let inflight = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let inflight2 = inflight.clone();
    t.set_responder(move |data| {
        let mut f = inflight2.lock().unwrap();
        *f += data.len();
        assert!(*f < 100, "在途 {} 字节", *f);
        let n = data.iter().filter(|b| **b == b'\n').count();
        *f -= data.len(); // 固件立即执行完
        "ok\r\n".repeat(n).into_bytes()
    });
    let lines: Vec<String> = (0..200).map(|i| format!("G1 X{i}Y{}", i * 2)).collect();
    m.stream_text(&lines.join("\n"), 0);
    let mut done = false;
    for step in 0..1000 {
        let evs = m.poll(step);
        if completes(&evs, false) > 0 {
            done = true;
            break;
        }
    }
    assert!(done);
    let want: String = lines.iter().map(|l| format!("{l}\n")).collect();
    assert_eq!(t.written_string(), want);
}

#[test]
fn grbl_eta_falls_back_to_sent_lines_then_weights() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let lines: Vec<String> = (1..=40).map(|i| format!("G1 X{}F600", i * 10)).collect();
    m.stream_text(&lines.join("\n"), 0);
    t.take_writes();
    // 还没回 ok：按已发行数粗估。发了 9 行（每行 11 字节），用了 900ms → 每行 100ms
    let sent = m.streamer.in_flight() as i64;
    assert_eq!(sent, 9);
    let eta = m.streamer.eta_ms(900);
    assert_eq!(eta, 900 + 100 * 40);
    // 回够 16 个 ok 之后切换到按权重计速（每行距离、速度一样，权重相同）
    for i in 0..16 {
        t.push_rx("ok\r\n");
        m.poll(1000 + i);
    }
    t.push_rx("ok\r\n");
    m.poll(2000);
    // 计速窗口起点在第 16 个 ok（t=1015），之后 1 行用 985ms
    let eta = m.streamer.eta_ms(2000);
    assert_eq!(eta, 2000 + 985 * (40 - 17));
}

// ---------------------------------------------------------------- Marlin / K_AT

fn marlin_connected(dialect: Dialect) -> (Machine, MockTransport) {
    let mut m = Machine::with_defaults(dialect);
    let t = MockTransport::new();
    assert!(m.connect(Box::new(t.clone()), "COM5", 250000, 0));
    assert_eq!(t.take_written_string(), "M115\n");
    (m, t)
}

#[test]
fn marlin_handshake_settings_and_files() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("start\nFIRMWARE_NAME:Marlin 2.0.9.3 (Github) SOURCE_CODE_URL:x\nok\n");
    let evs = m.poll(0);
    assert!(m.controller.is_connected());
    assert_eq!(m.controller.version(), Some("2.0.9"));
    assert!(has(
        &evs,
        &Event::Connected {
            port: "COM5".into(),
            baud: 250000
        }
    ));
    assert!(has(&evs, &Event::ResponseOk));

    t.push_rx("echo:  M92 X80.00 Y80.00 Z400.00 E93.00\necho:  M203 X500.00 Y500.00 Z5.00 E25.00\n");
    let evs = m.poll(0);
    assert_eq!(evs.iter().filter(|e| **e == Event::MarlinSettingsUpdated).count(), 2);
    let FirmwareSettings::Marlin(s) = &m.controller.firmware else {
        panic!()
    };
    assert_eq!(s.steps_per_unit, [80.0, 80.0, 400.0, 93.0]);
    assert_eq!(s.velocity, [500.0, 500.0, 5.0, 25.0]);

    t.push_rx("Begin file list\nA.GCO 123\nB.GCO 45\nEnd file list\nC.GCO\nFile deleted:A.GCO\n");
    let evs = m.poll(0);
    let files: Vec<&Event> = evs
        .iter()
        .filter(|e| matches!(e, Event::FileListEntry(_) | Event::FileDeleted(_)))
        .collect();
    assert_eq!(
        files,
        vec![
            &Event::FileListEntry("A.GCO 123".into()),
            &Event::FileListEntry("B.GCO 45".into()),
            &Event::FileDeleted("File deleted:A.GCO".into()),
        ]
    );
    // 回 \r\n 的 Marlin 也认得出 ok
    t.push_rx("ok\r\n");
    assert!(has(&m.poll(0), &Event::ResponseOk));
}

#[test]
fn marlin_commands_bytes() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("echo:Marlin 1.1.9\n");
    m.poll(0);
    m.pen(true);
    m.pen(false);
    m.jog(5.0, -5.0, 3.0, 10000.0).unwrap();
    m.go_home();
    m.set_zero();
    m.sleep();
    m.homing_cycle();
    m.unlock(); // Marlin 无
    m.reset(); // Marlin 无
    let w: Vec<String> = t
        .take_writes()
        .into_iter()
        .map(|b| String::from_utf8(b).unwrap())
        .collect();
    assert_eq!(
        w,
        vec![
            // G90 不刷新，和下一行一起写出
            "G90\nG1G90 Z0.0F20000\n",
            "G90\nG1G90 Z2.0F20000\n",
            "G91\nG0 X5.0Y-5.0F10000.0\n",
            "G90\nG0 X0Y0F10000\n",
            "G92X0.0Y0.0Z0\n",
            "M18\n",
            "G28 Z\n",
        ]
    );
}

#[test]
fn marlin_numbered_stream_and_resend() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("Marlin 2.1.2\n");
    m.poll(0);
    m.take_events();
    let lines = ["G28", "G1 X10", "G1 Y10", "G1 X0"];
    m.streamer.load_numbered(&m.controller, &lines);
    m.streamer.start(&mut m.controller, &mut m.port, 0);
    let sent = t.take_written_string();
    assert_eq!(
        sent,
        format!(
            "M110 N0\n{}\n{}\n{}\n{}\n",
            commands::marlin::with_checksum("G28", 1),
            commands::marlin::with_checksum("G1 X10", 2),
            commands::marlin::with_checksum("G1 Y10", 3),
            commands::marlin::with_checksum("G1 X0", 4)
        )
    );
    assert!(sent.contains("N2 G1 X10*83\n"));
    // 第 1 行（M110）、第 2 行（G28）应答了
    t.push_rx("ok\nok\n");
    m.poll(1);
    // 固件要求从第 2 行重发：已发未应答清空，从行号 2 起先只重发一行，等它应答了再接着灌
    t.push_rx("Error:checksum mismatch, Last Line: 1\nResend: 2\n");
    let evs = m.poll(1);
    assert!(has(&evs, &Event::Resend(2)));
    assert_eq!(t.take_written_string(), format!("{}\n", commands::marlin::with_checksum("G1 X10", 2)));
    assert_eq!(m.streamer.in_flight(), 1);
    // Resend 后面的 ok 是坏行的；原先在途的第 3、4 行到了固件也各报一次 Resend: 2 + ok：都不算，也不再重灌
    t.push_rx("ok\nError:Line Number is not Last Line Number+1, Last Line: 1\nResend: 2\nok\nResend: 2\nok\n");
    m.poll(1);
    assert_eq!(t.take_written_string(), "");
    assert_eq!(m.streamer.in_flight(), 1);
    // 重发的第 2 行应答了：恢复按窗口发
    t.push_rx("ok\n");
    m.poll(1);
    assert_eq!(
        t.take_written_string(),
        format!("{}\n{}\n", commands::marlin::with_checksum("G1 Y10", 3), commands::marlin::with_checksum("G1 X0", 4))
    );
}

#[test]
fn marlin_sd_upload_sequence() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("Marlin 2.1.2\n");
    m.poll(0);
    m.streamer.load_sd_upload(&m.controller, "job", "G28\n\nG1 X1\n");
    m.streamer.start(&mut m.controller, &mut m.port, 0);
    assert_eq!(
        t.take_written_string(),
        format!(
            "M110 N0\nM28 job.gco\n{}\n{}\nM29\n",
            commands::marlin::with_checksum("G28", 1),
            commands::marlin::with_checksum("G1 X1", 2)
        )
    );
}

#[test]
fn kat_banner_paper_and_stop() {
    let (mut m, t) = marlin_connected(Dialect::KAt);
    // K_AT 只认包含 "K_AT" 的横幅，普通 Marlin 横幅不算
    t.push_rx("Marlin 2.0\n");
    m.poll(0);
    assert!(!m.controller.is_connected());
    t.push_rx("K_AT v1.2.3 ready\n");
    m.poll(0);
    assert!(m.controller.is_connected());
    assert_eq!(m.controller.version(), Some("1.2.3"));

    t.push_rx("paper ready\nError: no paper\n");
    let evs = m.poll(0);
    assert_eq!(
        evs,
        vec![
            Event::Log("<<< paper ready".into()),
            Event::PaperReady,
            Event::Log("<<< Error: no paper".into()),
            Event::Alert(commands::kat::ERROR_ALERT.into()),
        ]
    );

    m.pen(true);
    m.pen(false);
    assert_eq!(t.take_written_string(), "G90\nG1G90 E0.2F4000\nG90\nG1G90 E6F4000\n");

    m.stream_text("G1 X1\n", 0);
    t.take_writes();
    m.stop(1);
    t.push_rx("ok\n");
    m.poll(2);
    // 停止：抬笔、出纸 X、出纸 Y
    assert_eq!(t.take_written_string(), "G1G90 E0.2F4000\nG0 X290 F3000\nG0 Y420 F8000\n");
}

// ---------------------------------------------------------------- EBB

fn ebb_connected() -> (Machine, MockTransport) {
    let mut m = Machine::with_defaults(Dialect::Ebb);
    let t = MockTransport::new();
    assert!(m.connect(Box::new(t.clone()), "COM7", 9600, 0));
    // 0x18，然后写固件设置的第一行（逐行等 OK）
    assert_eq!(t.take_writes(), vec![vec![0x18u8], b"SC,4,12000\n".to_vec()]);
    for want in ["SC,5,18000\n", "SC,11,750\n", "SC,12,750\n", "V\n"] {
        t.push_rx("OK\r\n");
        m.poll(0);
        assert_eq!(t.take_written_string(), want);
    }
    t.push_rx("EBBv13_and_above EB Firmware Version 2.4.2\r\n");
    let evs = m.poll(0);
    assert!(m.controller.is_connected());
    assert_eq!(m.controller.version(), Some("Version 2.4.2"));
    assert_eq!(completes(&evs, true), 1);
    assert_eq!(m.aux_streamers(), 0);
    (m, t)
}

#[test]
fn ebb_handshake_and_commands() {
    let (mut m, t) = ebb_connected();
    m.pen(true);
    m.jog(10.0, 0.0, 0.0, 10000.0).unwrap();
    m.jog(0.0, -2.5, 0.0, 10000.0).unwrap();
    assert_eq!(m.controller.ebb_position(), (1000, -250));
    m.go_home();
    m.sleep();
    m.reset();
    m.set_zero();
    assert_eq!(m.controller.ebb_position(), (0, 0));
    assert_eq!(
        t.take_written_string(),
        "SP,1,0\nXM,60,1000,0\nXM,15,0,-250\nXM,60,-1000,250\nEM,0,0\nS2,0,4\nR\n"
    );
    assert!(m.controller.pen_is_up());
    m.pen(false);
    assert!(!m.controller.pen_is_up());

    // Steamduino DrawCore 横幅：整行当版本
    let mut m2 = Machine::with_defaults(Dialect::Ebb);
    let t2 = MockTransport::new();
    m2.connect(Box::new(t2.clone()), "COM8", 115200, 0);
    t2.push_rx("Steamduino DrawCore v1\r\n");
    let evs = m2.poll(0);
    assert_eq!(m2.controller.version(), Some("Steamduino DrawCore v1"));
    assert!(has(&evs, &Event::ResponseOk));
    // EBB 的 OK 区分大小写
    t2.push_rx("ok\r\n");
    assert!(!has(&m2.poll(0), &Event::ResponseOk));
}

#[test]
fn ebb_streams_one_line_per_ok_with_static_eta() {
    let (mut m, t) = ebb_connected();
    m.stream_text("SP,0,200\nXM,60,1000,0\nXM,15,0,-250\nSP,1,0", 100);
    // EBB 窗口 -1：一次一行
    assert_eq!(t.take_written_string(), "SP,0,200\n");
    // 静态预计时间 = 各行毫秒数之和
    assert_eq!(m.streamer.eta_ms(100), 275);
    // 回 OK 继续发
    t.push_rx("OK\r\n");
    m.poll(150);
    assert_eq!(t.take_written_string(), "XM,60,1000,0\n");

    // 固件一直不回：剩余预计时间 (200-50+60=210) 的两倍过后，定时器当作收到 OK
    m.timer_tick(150 + 420);
    assert!(t.writes().is_empty());
    m.timer_tick(150 + 421);
    assert_eq!(t.take_written_string(), "XM,15,0,-250\n");
    let evs = m.take_events();
    assert!(has(
        &evs,
        &Event::Stream {
            aux: false,
            event: StreamEvent::ResponseTimeout
        }
    ));
}

// ---------------------------------------------------------------- Marlin SD 卡

#[test]
fn marlin_sd_list_delete_and_upload() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("FIRMWARE_NAME:Marlin 2.1.2\nok\n");
    m.poll(0);
    t.take_writes();

    // 读取SD卡：M20 → Begin/End file list 之间的行交给文件树
    m.send(sd::LIST, true);
    assert_eq!(t.take_written_string(), "M20\n");
    t.push_rx("Begin file list\nPAGE1.GCO 2048\nJOBS/A.GCO 10\nEnd file list\nok\n");
    let mut tree = sd::SdTree::new();
    for ev in m.poll(0) {
        if let Event::FileListEntry(line) = ev {
            assert!(tree.on_file_list_line(&line));
        }
    }
    assert_eq!(tree.file_count(), 2);
    assert_eq!(tree.list("").unwrap()[0].name, "JOBS");

    // 删除文件：M30 <路径> → File deleted
    m.send(&sd::delete_file("JOBS/A.GCO"), true);
    assert_eq!(t.take_written_string(), "M30 JOBS/A.GCO\n");
    t.push_rx("File deleted:JOBS/A.GCO\nok\n");
    for ev in m.poll(0) {
        if let Event::FileDeleted(line) = ev {
            assert!(tree.on_file_deleted(&line));
        }
    }
    assert_eq!(tree.file_count(), 1);

    // 保存到SD卡：逐行等 ok，M110 N0、M28、带校验和的行、M29
    assert!(m.start_sd_upload("job", "G0 X1\n; 注释\nG1 Y2\n", 0));
    assert!(!m.start_sd_upload("again", "G0 X1\n", 0), "上一个没传完不能再开");
    assert_eq!(m.sd_upload_progress(), Some(0.2), "5 行发出第 1 行");
    let mut sent = vec![t.take_written_string()];
    for _ in 0..4 {
        t.push_rx("ok\n");
        m.poll(0);
        sent.push(t.take_written_string());
    }
    // 逐行等应答：每个 ok 只放出下一行（注释行被跳过，不占行号）
    let want = [
        "M110 N0\n".to_string(),
        "M28 job.gco\n".to_string(),
        format!("{}\n", commands::marlin::with_checksum("G0 X1", 1)),
        format!("{}\n", commands::marlin::with_checksum("G1 Y2", 2)),
        "M29\n".to_string(),
    ];
    assert_eq!(sent, want);
    assert!(m.sd_upload_progress().is_some());
    assert!(!m.take_sd_upload_finished());
    t.push_rx("ok\n");
    m.poll(0);
    assert_eq!(m.sd_upload_progress(), None);
    assert!(m.take_sd_upload_finished());
    assert!(!m.take_sd_upload_finished());
    assert_eq!(t.take_written_string(), "", "主队列空闲，ok 不会触发别的发送");

    // 中途取消：补 M29，之后的 ok 不再发行
    assert!(m.start_sd_upload("two", "G0 X1\nG0 X2\n", 0));
    t.take_writes();
    assert!(m.cancel_sd_upload());
    assert_eq!(t.take_written_string(), "M29\n");
    t.push_rx("ok\nok\n");
    m.poll(0);
    assert_eq!(t.take_written_string(), "");
    assert!(!m.take_sd_upload_finished());
}

#[test]
fn sd_upload_only_on_idle_marlin() {
    let (mut g, _t) = grbl_connected(AppSettings::default(), "1.1h");
    assert!(!g.start_sd_upload("x", "G0 X1\n", 0), "Grbl 没有 SD 卡上传");
    let (mut k, _t2) = marlin_connected(Dialect::KAt);
    assert!(!k.start_sd_upload("x", "G0 X1\n", 0), "K_AT 模式不开放 SD 卡上传（仅 Marlin 支持）");
}

// ---------------------------------------------------------------- 读写机器固件参数

#[test]
fn grbl_read_and_write_params() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    assert!(m.read_firmware_params());
    assert_eq!(t.take_written_string(), "$$\n");
    assert!(m.controller.is_reading_settings());
    t.push_rx("$30=1000.000\r\n$31=0\r\n$110=2500\r\nok\r\n");
    let evs = m.poll(0);
    assert!(has(&evs, &Event::Settings));
    let FirmwareSettings::Grbl(gs) = &m.controller.firmware else { panic!() };
    assert_eq!(gs.kv.len(), 3);

    // 只下发变化的项，逐行等 ok
    let lines = m.write_grbl_params(&[(30, 1000.0), (31, 5.0), (110, 2500.5)], 0).unwrap();
    assert_eq!(lines, ["$31=5.0", "$110=2500.5"]);
    assert!(m.params_writing());
    assert_eq!(t.take_written_string(), "$31=5.0\n");
    assert!(m.write_grbl_params(&[(31, 6.0)], 0).is_err(), "上一批没写完");
    t.push_rx("ok\r\n");
    m.poll(0);
    assert_eq!(t.take_written_string(), "$110=2500.5\n");
    t.push_rx("ok\r\n");
    m.poll(0);
    assert!(!m.params_writing());
    assert_eq!(t.take_written_string(), "");

    assert!(m.write_grbl_params(&[(30, f32::NAN)], 0).is_err());
    assert_eq!(m.write_grbl_params(&[(30, 1000.0)], 0).unwrap(), Vec::<String>::new());
    assert_eq!(t.take_written_string(), "", "没有变化不发任何东西");
    assert!(m.write_marlin_params([0.0; 4], [0.0; 4], [0.0; 4], 0).is_err());
}

#[test]
fn marlin_read_write_and_factory_reset() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("FIRMWARE_NAME:Marlin 2.1.2\nok\n");
    m.poll(0);
    t.take_writes();

    assert!(m.read_firmware_params());
    assert_eq!(t.take_written_string(), "M501\n");
    t.push_rx("echo:  M92 X80.00 Y80.00 Z400.00 E93.00\necho:  M203 X500.00 Y500.00 Z5.00 E25.00\necho:  M201 X3000.00 Y3000.00 Z100.00 E10000.00\nok\n");
    let evs = m.poll(0);
    assert_eq!(evs.iter().filter(|e| **e == Event::MarlinSettingsUpdated).count(), 3);
    let FirmwareSettings::Marlin(ms) = &m.controller.firmware else { panic!() };
    assert_eq!(ms.steps_per_unit, [80.0, 80.0, 400.0, 93.0]);
    assert_eq!(ms.velocity, [500.0, 500.0, 5.0, 25.0]);
    assert_eq!(ms.acc, [3000.0, 3000.0, 100.0, 10000.0]);

    // 没有变化：什么都不发
    let lines = m
        .write_marlin_params([80.0, 80.0, 400.0, 93.0], [500.0, 500.0, 5.0, 25.0], [3000.0, 3000.0, 100.0, 10000.0], 0)
        .unwrap();
    assert!(lines.is_empty());
    assert_eq!(t.take_written_string(), "");

    // 只改最大速度：M203 + M500，逐行等 ok
    let lines = m
        .write_marlin_params([80.0, 80.0, 400.0, 93.0], [600.0, 500.0, 5.0, 25.0], [3000.0, 3000.0, 100.0, 10000.0], 0)
        .unwrap();
    assert_eq!(lines, ["M203 X600.0 Y500.0 Z5.0 E25.0", "M500"]);
    assert_eq!(t.take_written_string(), "M203 X600.0 Y500.0 Z5.0 E25.0\n");
    t.push_rx("ok\n");
    m.poll(0);
    assert_eq!(t.take_written_string(), "M500\n");
    t.push_rx("ok\n");
    m.poll(0);
    assert!(!m.params_writing());

    assert!(m.marlin_factory_reset());
    assert_eq!(t.take_written_string(), "M502\nM500\nM501\n");
}

#[test]
fn params_not_for_kat_and_ebb() {
    let (mut k, t) = marlin_connected(Dialect::KAt);
    assert!(!k.read_firmware_params());
    assert!(!k.marlin_factory_reset());
    assert!(k.write_marlin_params([1.0; 4], [1.0; 4], [1.0; 4], 0).is_err());
    assert_eq!(t.take_written_string(), "");
}

#[test]
fn round5_grbl_apply_lines_skips_laser_and_bachin_and_elapsed_freezes_on_pause() {
    use bh_serial::{GrblPenType, GrblSettings};

    let servo = GrblSettings { pen_type: GrblPenType::Servo, pen_up_pos: 60, pen_down_pos: 10, ..Default::default() };
    assert_eq!(servo.apply_lines(), vec!["$30=60", "$31=10", "$6=1"]);

    let laser = GrblSettings { pen_type: GrblPenType::Laser, ..Default::default() };
    assert!(laser.apply_lines().is_empty(), "Laser 模式不应覆盖 $30/$31/$6");

    let bachin = GrblSettings { pen_type: GrblPenType::ServoBachin, ..Default::default() };
    assert!(bachin.apply_lines().is_empty(), "Servo_bachin 模式不应覆盖 $30/$31/$6");

    // 暂停期间 elapsed_ms 应冻结，恢复后扣除暂停时长
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    m.stream_text("G0 X1Y1\nG1 X10Y10\nG1 X20Y20\n", 1000);
    t.take_writes();
    assert_eq!(m.streamer.elapsed_ms(1500), 500);
    m.streamer.toggle_pause(&mut m.controller, &mut m.port, 1500);
    assert_eq!(m.streamer.elapsed_ms(1500), 500);
    assert_eq!(m.streamer.elapsed_ms(9500), 500, "暂停 8 秒内已用时必须冻结");
    m.streamer.toggle_pause(&mut m.controller, &mut m.port, 9500);
    assert_eq!(m.streamer.elapsed_ms(9800), 800, "恢复后仅累加实际书写时长");
}

#[test]
fn grbl_resume_keeps_pen_up_when_paused_in_a_travel() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    // 抬笔以后正在空走时暂停
    let travel: String = (0..30).map(|i| format!("G0 X{i}0 Y{i}0\n")).collect();
    m.stream_text(&format!("G1G90 Z5.0F10000\nG1 X1 Y1\nG1G90 Z0.0F10000\n{travel}"), 0);
    t.push_rx("ok\r\nok\r\nok\r\n");
    m.poll(1);
    m.toggle_pause(2);
    while m.streamer.in_flight() > 0 {
        t.push_rx("ok\r\n");
        m.poll(3);
    }
    assert!(m.streamer.is_running() && m.streamer.is_paused());
    t.take_writes();
    // 继续：暂停前笔是抬着的，补发抬笔，不落笔
    m.toggle_pause(4);
    let s = t.take_written_string();
    assert!(s.starts_with("G1G90 Z0.0F10000\n"), "{s}");
    assert!(!s.contains("Z5.0"), "{s}");
}

#[test]
fn grbl_param_error_releases_the_aux_queue() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    assert!(m.read_firmware_params());
    t.push_rx("$30=1000.000\r\n$31=0\r\nok\r\n");
    m.poll(0);
    m.write_grbl_params(&[(30, 900.0), (31, 5.0)], 0).unwrap();
    assert!(m.params_writing());
    // 机器不在 Idle：$30= 回 error:8；临时队列要当它应答过，接着发下一行，最后结束
    t.push_rx("error:8\r\n");
    m.poll(0);
    assert!(t.take_written_string().ends_with("$31=5.0\n"));
    t.push_rx("ok\r\n");
    m.poll(0);
    assert!(!m.params_writing());
}

#[test]
fn marlin_sd_open_failed_stops_the_upload() {
    let (mut m, t) = marlin_connected(Dialect::Marlin);
    t.push_rx("FIRMWARE_NAME:Marlin 2.1.2\nok\n");
    m.poll(0);
    t.take_writes();
    assert!(m.start_sd_upload("toolongname", "G28\nG1 X1\nG1 X2\n", 0));
    t.take_writes();
    t.push_rx("ok\nopen failed, File: toolongname.gco.\nok\n");
    let evs = m.poll(1);
    assert!(evs.iter().any(|e| matches!(e, Event::Alert(a) if a.starts_with(bh_serial::machine::SD_OPEN_FAILED))));
    assert!(m.sd_upload_progress().is_none());
    // 后面的内容一行都没发
    t.push_rx("ok\nok\n");
    m.poll(2);
    assert!(!t.take_written_string().contains("G1 X"));
}

#[test]
fn resume_restores_feed_and_relative_mode() {
    let (mut m, t) = grbl_connected(AppSettings::default(), "1.1h");
    let rel: String = (0..30).map(|_| "X1 Y1\n".to_string()).collect();
    m.stream_text(&format!("G91\nG1 X1 F1500\n{rel}"), 0);
    t.push_rx("ok\r\nok\r\n");
    m.poll(1);
    m.toggle_pause(2);
    while m.streamer.in_flight() > 0 {
        t.push_rx("ok\r\n");
        m.poll(3);
    }
    t.take_writes();
    m.toggle_pause(4);
    let s = t.take_written_string();
    // 落笔（G1G90 Z..F10000）以后补一行还原成相对坐标、写字速度
    assert!(s.starts_with("G1G90 Z5.0F10000\nG1 G91 F1500\nX1 Y1\n"), "{s}");
}

#[test]
fn start_paused_sends_nothing_until_resume() {
    let (mut m, t) = marlin_connected(Dialect::KAt);
    t.push_rx("K_AT v1\n");
    m.poll(0);
    t.take_writes();
    m.streamer.load_numbered(&m.controller, &["G1 X1", "G1 X2"]);
    m.streamer.start_paused(&mut m.controller, 0);
    assert!(m.streamer.is_running() && m.streamer.is_paused());
    assert_eq!(t.take_written_string(), "");
    m.toggle_pause(1);
    let s = t.take_written_string();
    assert!(s.starts_with(&format!("{}\nM110 N0\n", commands::kat::pen(true))), "{s}");
}

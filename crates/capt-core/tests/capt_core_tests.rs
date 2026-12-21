use capt_core::*;
use std::sync::Arc;

fn ref_compress_band(
    output: &mut [u8],
    band: &[u8],
    line_size: usize,
    n_lines: usize,
    eob_type: HiScoaEobType,
) -> usize {
    let hp = HiScoaParams::default();
    let input_len = line_size * n_lines;
    output.fill(0);
    let mut origin_bytes = [0u8; 16];
    let mut origin = [
        hp.origin0 + line_size as i32,
        0,
        hp.origin2 + line_size as i32,
        hp.origin3,
        hp.origin4,
        hp.origin5,
    ];
    let mut input_pos = 0usize;
    let mut bit_pos = 0usize;
    let mut n_bytes = 0usize;
    let out_bit_size = output.len() * 8;

    let push_bits = |out: &mut [u8], bp: &mut usize, bits: u32, mut count: usize| {
        while count > 0 && *bp < out_bit_size {
            let idx = *bp / 8;
            let avail = 8 - *bp % 8;
            let take = count.min(avail);
            let mask = ((255u32 >> (8 - take)) << (avail - take)) as u8;
            let shifted = (bits >> (count - take)) << (avail - take);
            let mut b = out[idx] ^ 0x43;
            b &= !mask;
            b |= mask & (shifted as u8);
            out[idx] = b ^ 0x43;
            *bp += take;
            count -= take;
        }
    };
    let find_msb = |v: u32| -> usize {
        if v == 0 { 0 } else { (32 - v.leading_zeros()) as usize }
    };
    let try_match_ref = |ipos: usize, diff: i32| -> usize {
        if diff <= 0 || ipos < diff as usize {
            return 0;
        }
        let d = diff as usize;
        let mut cur = ipos;
        let max = input_len.min(ipos + 512 + 127);
        while cur < max && band[cur] == band[cur - d] {
            cur += 1;
            if cur >= input_len || cur >= ipos + 512 + 127 || cur % line_size == 0 {
                break;
            }
        }
        cur - ipos
    };

    while input_pos < input_len {
        let mut best_idx = 0usize;
        let mut best_len = 0usize;
        for i in 0..6 {
            if origin[i] != 0 {
                let m = try_match_ref(input_pos, origin[i]);
                if m > best_len {
                    best_idx = i;
                    best_len = m;
                }
            }
        }
        if best_len > 1 {
            let mut rem = best_len;
            if rem > 127 {
                let hi = (rem / 128) as u32;
                let bits = find_msb(hi) - 1;
                push_bits(output, &mut bit_pos, 252, 8);
                push_bits(output, &mut bit_pos, bits as u32, 2);
                push_bits(output, &mut bit_pos, !hi, bits);
                rem %= 128;
            }
            push_bits(output, &mut bit_pos, 4294967294, best_idx + 1);
            if best_idx == 2 {
                push_bits(output, &mut bit_pos, 0, 1);
            }
            match rem {
                0 => push_bits(output, &mut bit_pos, 63, 6),
                1 => push_bits(output, &mut bit_pos, 0, 2),
                2 => push_bits(output, &mut bit_pos, 3, 3),
                3 => push_bits(output, &mut bit_pos, 2, 3),
                _ => {
                    let c = find_msb(rem as u32) - 1;
                    push_bits(output, &mut bit_pos, 4294967294, c);
                    push_bits(output, &mut bit_pos, !(rem as u32), c);
                }
            }
            if best_idx == 2 {
                origin.swap(0, 2);
            }
            if best_idx == 5 {
                origin.swap(3, 5);
            }
            input_pos += best_len;
            continue;
        }
        let cur_b = band[input_pos];
        let mut found = false;
        for i in 0..n_bytes {
            if cur_b == origin_bytes[i] {
                for k in (1..=i).rev() {
                    origin_bytes[k] = origin_bytes[k - 1];
                }
                origin_bytes[0] = cur_b;
                push_bits(output, &mut bit_pos, 0x20 | (((15 - i) as u32) & 0xF), 6);
                input_pos += 1;
                found = true;
                break;
            }
        }
        if found {
            continue;
        }
        if n_bytes < 16 {
            n_bytes += 1;
        }
        for k in (1..n_bytes).rev() {
            origin_bytes[k] = origin_bytes[k - 1];
        }
        origin_bytes[0] = cur_b;
        if cur_b == 0 {
            push_bits(output, &mut bit_pos, 253, 8);
        } else {
            push_bits(output, &mut bit_pos, 0xD00 | (cur_b as u32), 12);
        }
        input_pos += 1;
    }

    push_bits(output, &mut bit_pos, 254, 8);
    push_bits(output, &mut bit_pos, eob_type as u32, 2);
    let pad_bits = 32 - bit_pos % 32;
    push_bits(output, &mut bit_pos, u32::MAX, pad_bits);
    bit_pos / 8
}

#[test]
fn hiscoa_matches_csharp_byte_by_byte_reference() {
    let line_size = 588;
    let n_lines = 70;
    for kind in 0..3 {
        let mut band = vec![0u8; line_size * n_lines];
        if kind == 1 {
            for y in 0..n_lines {
                let val = if y % 3 == 0 { 0xAA } else if y % 2 == 0 { 0x55 } else { ((y * 17) & 0xFF) as u8 };
                band[y * line_size..(y + 1) * line_size].fill(val);
                if y % 5 == 0 {
                    band[y * line_size + 123] = 0x7E;
                }
            }
        } else if kind == 2 {
            let mut state = 0x12345678u32;
            for b in &mut band {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (state >> 24) as u8;
            }
            band[100..1500].fill(0x00);
            let src_copy: Vec<u8> = band[1200..2100].to_vec();
            band[1200 + line_size..2100 + line_size].copy_from_slice(&src_copy);
        }
        let mut actual = vec![0u8; line_size * n_lines * 2 + 128];
        let mut expected = vec![0u8; actual.len()];
        let alen = HiScoaEncoder::compress_band(&mut actual, &band, line_size, n_lines, HiScoaEobType::Last, None).unwrap();
        let elen = ref_compress_band(&mut expected, &band, line_size, n_lines, HiScoaEobType::Last);
        assert_eq!(elen, alen, "pattern {kind} len mismatch");
        assert_eq!(&expected[..elen], &actual[..alen], "pattern {kind} bytes mismatch");
    }
}

#[test]
fn raster_toner_usage_and_bgra_threshold_match_reference() {
    let mut state = 42u32;
    for len in [0usize, 1, 7, 8, 9, 15, 63, 64, 65, 4099] {
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            *b = (state >> 16) as u8;
        }
        let total_px = (len * 8).saturating_sub(3).max(1) as i32;
        let expected_black: i64 = buf.iter().map(|b| b.count_ones() as i64).sum::<i64>().min(total_px as i64);
        let (black, cov, equiv) = RasterProcessor::calculate_toner_usage(&buf, total_px);
        assert_eq!(expected_black, black);
        assert!((cov - (black as f64 * 100.0 / total_px as f64)).abs() < 1e-9);
        assert!((equiv - cov / 5.0).abs() < 1e-9);
    }

    for (w, h, ts) in [(64usize, 16usize, false), (131, 29, false), (131, 29, true)] {
        let mut bgra = vec![0u8; w * h * 4];
        for (i, b) in bgra.iter_mut().enumerate() {
            *b = ((i * 37 + 11) & 0xFF) as u8;
        }
        let gray: Vec<u8> = bgra
            .chunks_exact(4)
            .map(|p| (((p[2] as u32) * 77 + (p[1] as u32) * 150 + (p[0] as u32) * 29) >> 8) as u8)
            .collect();
        let dst_w = ((w + 7) / 8) * 8;
        let via_gray = RasterProcessor::gray8_to_mono1bpp(&gray, w, h, dst_w, h, DitheringMode::Threshold, 128, ts);
        let direct = RasterProcessor::bgra32_to_mono1bpp_threshold(&bgra, w, h, dst_w, h, 128, ts);
        assert_eq!(via_gray, direct);
    }
}

#[test]
fn bridge_config_deserializes_csharp_schema_cleanly() {
    let sample = r#"{
      "schemaVersion": 1,
      "role": "WifiServer",
      "listenPort": 16310,
      "discoveryPort": 16311,
      "server": {
        "instanceId": "d826793b-9278-4f60-a7b4-46e560daa43d",
        "displayName": "DESKTOP-05QJ6LH",
        "primaryMac": "CC:6B:1E:16:49:C7",
        "allMacs": ["CC:6B:1E:16:49:C7"],
        "pairedClients": [
          {
            "clientId": "DESKTOP-MIREFE2-diman",
            "clientName": "DESKTOP-MIREFE2",
            "tokenHash": "6e69",
            "pairedAtUtc": "2026-11-24T22:29:41.7102657+00:00"
          }
        ],
        "activePin": null,
        "activePinExpiresAtUtc": null
      },
      "client": {
        "pairedServer": null,
        "lastEnteredIp": "",
        "wol": { "enabled": true, "wakeWaitSeconds": 15, "packetBurstCount": 3 },
        "offlineSpool": { "enabled": true, "maxBufferedJobs": 20, "retryIntervalMs": 4000 }
      },
      "toner": {
        "capacityEquivalentPages": 2000,
        "equivalentPagesUsed": 83.25,
        "physicalPagesSinceReset": 87,
        "lastResetAtUtc": "2026-11-25T21:41:06.3666845+00:00"
      }
    }"#;
    let cfg: BridgeConfig = serde_json::from_str(sample).unwrap();
    assert_eq!(cfg.role, BridgeRole::WifiServer);
    assert_eq!(cfg.server.display_name, "DESKTOP-05QJ6LH");
    assert_eq!(cfg.server.paired_clients.len(), 1);
    assert_eq!(cfg.toner.physical_pages_since_reset, 87);
    assert_eq!(cfg.toner.remaining_pages_estimate(), 1917);

    let prof: PrintProfile = serde_json::from_str(r#"{"preset":0,"dithering":0,"threshold":135}"#).unwrap();
    assert_eq!(prof.preset, PrintPreset::Document);
    assert_eq!(prof.dithering, DitheringMode::Threshold);
    let ser = serde_json::to_string(&prof).unwrap();
    assert!(ser.contains("\"preset\":0"));
    assert!(ser.contains("\"dithering\":0"));
}

#[test]
fn nup_and_page_ranges_and_qr_work() {
    let ranges = PageRangeHelper::try_parse(Some("1, 3-4")).unwrap();
    assert_eq!(PageRangeHelper::resolve_zero_based_indices(&ranges, 5), vec![0, 2, 3]);
    let pages: Vec<PrintPageData> = (0..4)
        .map(|i| PrintPageData {
            mono_1bpp: Arc::new(vec![if i % 2 == 0 { 0xAA } else { 0x55 }; 64 * 64]),
            line_size_bytes: 64,
            line_count: 64,
        })
        .collect();
    let nup = RasterProcessor::apply_n_up_layout(pages, 2, &PaperFormat::a4());
    assert_eq!(nup.len(), 2);
    let svg = render_qr_svg("CANON|192.168.0.107|16310|123456").unwrap();
    assert!(svg.starts_with("<svg"));
    assert!(svg.contains("<rect"));
}

#[test]
fn capt_status_no_paper_guards_prevent_false_positives() {
    // Transient no_paper1 while ready1 is set must NOT trigger NoPaper
    let mut st = CaptStatus::default();
    st.words[0] = 0x8000 | 0x0002; // ready1 + no_paper1
    assert!(!st.confirmed_no_paper_idle());
    assert!(!st.confirmed_no_paper_during_print());
    assert_eq!(st.to_health_state(), PrinterHealthState::Ready);

    // no_paper1 while warming up or printing must NOT override WarmingUp/Printing
    st.words[0] = 0x0002;
    st.words[1] = 0x0001; // power_up
    assert!(!st.confirmed_no_paper_during_print());
    assert_eq!(st.to_health_state(), PrinterHealthState::WarmingUp);

    st.words[1] = 0x0004; // printing
    assert!(!st.confirmed_no_paper_during_print());
    assert_eq!(st.to_health_state(), PrinterHealthState::Printing);

    // Both no_paper flags, not ready, not actively working => confirmed NoPaper
    st.words[0] = 0x0002; // no_paper1
    st.words[1] = 0x4000; // no_paper2
    assert!(st.confirmed_no_paper_during_print());
    assert!(st.confirmed_no_paper_idle());
    assert_eq!(st.to_health_state(), PrinterHealthState::NoPaper);
}

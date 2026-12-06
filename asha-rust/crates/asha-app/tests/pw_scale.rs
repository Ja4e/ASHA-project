//! The pw-publish scale authority's degenerate-range refusal
//! (finding 1): a hardware volume scale with `max <= min` (or any
//! non-finite bound, should the bounds ever widen beyond i32) must
//! be REFUSED — never answered with full volume. The old closure
//! returned `1.0` (the AVRCP maximum) for every degenerate range,
//! silently requesting full hardware volume.

// The helper under test is the publish closure's scale translation;
// it is compiled on the pipewire feature (the publish surface's
// build), and this suite follows it so the two can never drift.

#[cfg(feature = "pipewire")]
mod scale_cases {
    use asha_app::app::raw_to_linear;

    const SINK: &str = "bt_a2dp";

    fn err_of(r: Result<f32, String>) -> String {
        r.expect_err("invalid scale must be refused, not translated")
    }

    /// `max == min`: refused (the old code returned 1.0 here).
    #[test]
    fn equal_bounds_are_refused() {
        let e = err_of(raw_to_linear(SINK, 64, 100, 100));
        assert!(
            e.contains("max == min"),
            "diagnostic names the empty range: {e}"
        );
        assert!(e.contains(SINK), "diagnostic names the sink: {e}");
    }

    /// `max < min`: refused (an inverted range is a probe error).
    #[test]
    fn inverted_bounds_are_refused() {
        let e = err_of(raw_to_linear(SINK, 50, 200, 100));
        assert!(
            e.contains("max < min"),
            "diagnostic names the inversion: {e}"
        );
    }

    /// EQUAL bounds AT THE INTEGER EXTREMES: refused — the i32
    /// contract's degenerate gate covers every corner (a NaN, were a
    /// caller to degrade one onto the i32 boundary, can only ever
    /// land in an equal/inverted pairing like these; i32 itself is
    /// NaN-incapable by construction, so these tests name what the
    /// function actually receives: integers).
    #[test]
    fn equal_bounds_at_the_extremes_are_refused() {
        assert!(raw_to_linear(SINK, 64, 0, 0).is_err());
        // Equal at the extremes, not just at zero.
        assert!(raw_to_linear(SINK, 0, i32::MAX, i32::MAX).is_err());
        assert!(raw_to_linear(SINK, 0, i32::MIN, i32::MIN).is_err());
        // Negative equal bounds too (the ASHA range's shape).
        assert!(raw_to_linear(SINK, -1, -64, -64).is_err());
        // The output contract: no path yields a non-finite linear
        // (division by a validated positive span, then clamped).
        assert!(raw_to_linear(SINK, 64, 0, 127).unwrap().is_finite());
    }

    /// INTEGER extremes: the full i32 span is a VALID range (the
    /// saturating casts a caller might make from unrepresentable
    /// floats land on finite integers the function handles
    /// correctly — inverted or empty when degenerate, a real range
    /// otherwise). An unrepresentable span can never reach the
    /// division as itself.
    #[test]
    fn integer_extremes_are_handled_not_pretended_to_be_infinities() {
        // f32::INFINITY as i32 saturates (i32::MAX/MIN) — a FINITE
        // degenerate case: the saturated full span is a real range.
        let sat_max = f32::INFINITY as i32; // i32::MAX
        let sat_min = f32::NEG_INFINITY as i32; // i32::MIN
        assert!(raw_to_linear(SINK, 0, sat_min, sat_max).is_ok());
        // The same value on BOTH ends: equal after saturation -> the
        // empty-range refusal.
        assert!(raw_to_linear(SINK, 5, sat_max, sat_max).is_err());
        // A "min" saturated HIGH above a finite max: inverted -> the
        // inversion refusal.
        assert!(raw_to_linear(SINK, 5, sat_max, 127).is_err());
    }

    /// A valid minimum raw maps to linear 0.0.
    #[test]
    fn valid_minimum_maps_to_zero() {
        assert_eq!(raw_to_linear(SINK, 0, 0, 127).unwrap(), 0.0);
        assert_eq!(raw_to_linear(SINK, -128, -128, 0).unwrap(), 0.0);
    }

    /// A valid maximum raw maps to linear 1.0.
    #[test]
    fn valid_maximum_maps_to_one() {
        let l = raw_to_linear(SINK, 127, 0, 127).unwrap();
        assert!((l - 1.0).abs() < f32::EPSILON, "127/127 -> 1.0, got {l}");
        let l = raw_to_linear(SINK, 0, -128, 0).unwrap();
        assert!((l - 1.0).abs() < f32::EPSILON, "0/-128..0 -> 1.0, got {l}");
    }

    /// Intermediate values: the exact AVRCP midpoint (64 of 0..=127)
    /// and the ASHA midpoint (-64 of -128..=0) land on ~0.5, and a
    /// quarter position lands on ~0.25.
    #[test]
    fn intermediate_values_translate_linearly() {
        let mid = raw_to_linear(SINK, 64, 0, 127).unwrap();
        assert!((mid - 0.5).abs() < 0.01, "64/127 ~= 0.5, got {mid}");
        let asha_mid = raw_to_linear(SINK, -64, -128, 0).unwrap();
        assert!(
            (asha_mid - 0.5).abs() < 0.01,
            "-64/-128..0 ~= 0.5, got {asha_mid}"
        );
        let quarter = raw_to_linear(SINK, 32, 0, 127).unwrap();
        assert!(
            (quarter - 0.25).abs() < 0.01,
            "32/127 ~= 0.25, got {quarter}"
        );
    }

    /// Out-of-range raws clamp onto the nearest end (0.0 / 1.0),
    /// never past it — the overflow-safe guarantee.
    #[test]
    fn out_of_range_raws_clamp() {
        assert_eq!(raw_to_linear(SINK, -5, 0, 127).unwrap(), 0.0);
        let over = raw_to_linear(SINK, 1000, 0, 127).unwrap();
        assert!(
            (over - 1.0).abs() < f32::EPSILON,
            "1000 clamps to 1.0, got {over}"
        );
        // Extreme i32 spans cannot overflow (i64 widening).
        let extreme = raw_to_linear(SINK, 0, i32::MIN, i32::MAX).unwrap();
        assert!(
            (extreme - 0.5).abs() < 1e-6,
            "midpoint of the full i32 span, got {extreme}"
        );
    }

    /// No write on an invalid range: the ERROR is what reaches the
    /// dispatcher (the lane records the failure; the write surface
    /// `set_node_hardware_volume` is never called — the dispatcher's
    /// write closure short-circuits on `Err` BEFORE the transport
    /// call, the same contract every other refusal in the closure
    /// already follows).
    #[test]
    fn invalid_range_produces_error_not_full_volume() {
        // The degenerate scale that used to yield 1.0:
        let r = raw_to_linear(SINK, 64, 100, 100);
        let e = err_of(r);
        // The diagnostic must carry the refusal semantics AND the
        // bounds — the "useful diagnostic" contract.
        assert!(e.contains("min=100, max=100"), "bounds in diagnostic: {e}");
        assert!(e.contains("refused"), "refusal stated: {e}");
        assert!(
            e.contains("previous valid volume state stands"),
            "state-preservation stated: {e}"
        );
    }
}

#[cfg(not(feature = "pipewire"))]
mod scale_cases {
    // On the legacy build the publish surface does not exist; the
    // degenerate-scale refusal is compiled out with it. The suite
    // stays present so the file (and its documentation of the
    // contract) is feature-independent.
    #[test]
    fn scale_authority_is_pipewire_gated() {
        // No assertion to make without the surface; the build check
        // itself is the contract.
    }
}

// ---- The route-probe verdict's three outcomes (finding 3) ----
// Ok(Some) = route exists (flags decide), Ok(None) = no route
// surface, Err = lookup failed (unknown state). Never conflated:
// the old `.ok().flatten()` folded every failure into absence.
#[cfg(feature = "pipewire")]
mod route_probe_cases {
    use asha_app::app::route_probe_verdict;
    use asha_audio::pw_pod::ParsedVolumes;

    fn hw_route(hardware: bool, step: Option<f32>) -> ParsedVolumes {
        ParsedVolumes {
            channel: vec![0.5],
            scalar: Some(0.5),
            hardware,
            muted: false,
            soft: Some(vec![1.0]),
            volume_step: step,
        }
    }

    /// 1. Route successfully discovered: the hardware + step flags
    ///    decide — a full surface is mediated.
    #[test]
    fn a_discovered_hardware_route_is_mediated() {
        let route = Some(Ok(Some(hw_route(true, Some(0.007874016)))));
        assert!(route_probe_verdict(route));
    }

    /// 1b. A discovered route WITHOUT the hardware surface (a
    ///     software-only route, or no volumeStep): not mediated —
    ///     the honest absence.
    #[test]
    fn a_discovered_software_route_is_not_mediated() {
        assert!(!route_probe_verdict(Some(Ok(Some(hw_route(false, None))))));
        assert!(!route_probe_verdict(Some(Ok(Some(hw_route(true, None))))));
        assert!(!route_probe_verdict(Some(Ok(Some(hw_route(
            false,
            Some(0.01)
        ))))));
    }

    /// 2. No Route property (Ok(None)): the honest P0.3 absence —
    ///    not mediated, and DISTINCT from an error.
    #[test]
    fn an_absent_route_is_not_mediated() {
        assert!(!route_probe_verdict(Some(Ok(None))));
    }

    /// 3. Probe error (the backend failed): UNKNOWN state — the
    ///    verdict is the architecture's explicit failure semantics
    ///    (unverifiable, software serves), never a guessed surface.
    #[test]
    fn a_probe_error_is_not_a_mediated_surface() {
        use asha_audio::pw::PwCallError;
        assert!(!route_probe_verdict(Some(Err(
            PwCallError::OperationFailed(
                "the native backend did not answer within 30 s".to_owned()
            )
        ))));
        assert!(!route_probe_verdict(Some(Err(
            PwCallError::BackendUnavailable("the PipeWire server connection was lost".to_owned())
        ))));
    }

    /// 4/5. Node removed during the probe / completion after
    ///      removal: the TYPED NodeGone variant is the removal-race
    ///      answer — classified as unknown (not mediated), and the
    ///      CALLER logs it at DEBUG (the churn is expected on every
    ///      disconnect). The classification rides the VARIANT: the
    ///      human-readable text is irrelevant to control flow.
    #[test]
    fn the_node_removal_race_is_unknown_not_mediated() {
        use asha_audio::pw::PwCallError;
        assert!(!route_probe_verdict(Some(Err(PwCallError::NodeGone {
            sink: "bluez_output.X".to_owned(),
            operation: "read Route",
        }))));
    }

    /// 6. Probe cancellation during shutdown: the backend loop gone
    ///    (the channel's send fails) — unknown state, not mediated,
    ///    never a hang (the answer is immediate).
    #[test]
    fn shutdown_cancellation_is_unknown_not_mediated() {
        use asha_audio::pw::PwCallError;
        assert!(!route_probe_verdict(Some(Err(
            PwCallError::BackendUnavailable("backend loop gone".to_owned())
        ))));
    }

    /// 7. No backend handle at all (the startup wiring race, the
    ///    legacy build): not mediated, quietly.
    #[test]
    fn no_backend_handle_is_not_mediated() {
        assert!(!route_probe_verdict(None));
    }
}

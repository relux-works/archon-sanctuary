use sanctuary_wire::{Notice, Selection, digest_notice_mode};

/// Captured from the actual sessionhost.digestNoticeMode via the isolated Go
/// overlay oracle in sanctuary-store/tests/go_reference.rs (Go 1.25.5).
#[test]
fn go_computed_sha256_vectors() {
    let selection = Selection {
        vendor: "fixture".into(),
        model: "tiny".into(),
        reasoning: "low".into(),
    };
    let cases = [
        (
            "plain",
            "board/story",
            "",
            false,
            false,
            "",
            "9845142455a4dfbc47f267886f937010a7868ddfca53c39a126904b0891dd636",
        ),
        (
            "html",
            "",
            "<>&",
            false,
            false,
            "synthetic",
            "d835a536b6d932243943cda94359543e37e6b997761dd30c06b61f000afdb8a6",
        ),
        (
            "urgent",
            "ref",
            "<>&",
            true,
            false,
            "",
            "e6a6431c9731e5203f3b10a28d3ef6dc606cdf32f1370204dc98d2feb4af16a0",
        ),
        (
            "interrupt",
            "ref",
            "",
            false,
            true,
            "synthetic",
            "481a904dce2a26dfa405411f3829aa090c7fe6d0397fbbb429c91ac74465f736",
        ),
        (
            "both",
            "",
            "<>& 🦀\u{2028}\u{2029}",
            true,
            true,
            "",
            "bc918efd67b5cffbeadbe83b18ab89fb7094c29d1a2623e91cd2e1d849379110",
        ),
        (
            "controls",
            "quote\"\\\u{8}\u{c}\n\r\t\u{1}\u{1f}",
            "\\u003c",
            false,
            false,
            "",
            "b7fd0a1f18b8800dbf18440069aaea9db0a11d1e1792bc93f93ccdcaefceefcf",
        ),
        (
            "work",
            "<>&",
            "λ\u{2028}\u{2029}",
            true,
            true,
            "work-reference",
            "9cea3de47590f9d9b2ed18a3d8e2d8da8aa40358b2ab93fd9b47c366b502a861",
        ),
        (
            "other",
            "ref",
            "",
            false,
            false,
            "future-mode",
            "84210ff0c91bfcec1d4715a73a207cef4e5930d477bb44e0ce12d2f13b96823b",
        ),
    ];
    for (id, reference, prompt, urgent, interrupt, mode, expected) in cases {
        let notice = Notice {
            id: id.into(),
            reference: reference.into(),
            prompt: prompt.into(),
            urgent,
            interrupt,
        };
        assert_eq!(
            digest_notice_mode(mode, &notice, &selection),
            expected,
            "{id}"
        );
    }
}

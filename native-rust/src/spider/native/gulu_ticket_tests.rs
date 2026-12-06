use super::*;

#[test]
fn installed_co4k_and_rose_branches_encode_ticket_delimiters_locally() {
    for (input, expected) in [
        ("CO4K_ab+cd/ef==", "CO4K_ab+cd%2Fef%3D%3D"),
        ("rose_a+b:c,d_e-f", "rose_a+b:c,d_e-f"),
        (
            "CO4K_a+b?url=x&token=y#z",
            "CO4K_a+b%3Furl%3Dx%26token%3Dy%23z",
        ),
    ] {
        assert_eq!(normalize(input).unwrap(), expected);
    }
}

#[test]
fn only_exact_installed_prefixes_enter_the_special_branch() {
    for input in [
        "co4k_a+b/c",
        "ROSE_a+b/c",
        "CO4K+a/b",
        "rose+a/b",
        "other_CO4K_a+b/c",
    ] {
        assert!(matches!(normalize(input).unwrap(), Cow::Borrowed(value) if value == input));
    }
}

#[test]
fn uppercase_encoded_plus_guard_preserves_every_original_byte() {
    for input in ["CO4K_a+b%2B/c==?signature=a%2Fb+keep", "rose_%2B+a/b"] {
        assert!(matches!(normalize(input).unwrap(), Cow::Borrowed(value) if value == input));
    }
    assert_eq!(normalize("CO4K_a+b%2b/c").unwrap(), "CO4K_a+b%252b%2Fc");
}

#[test]
fn absence_of_literal_plus_preserves_opaque_and_encoded_tickets() {
    for input in ["CO4K_a/b==", "rose_a%20b/c", "CO4K_a b:c,d", "CO4K_", ""] {
        assert!(matches!(normalize(input).unwrap(), Cow::Borrowed(value) if value == input));
    }
}

#[test]
fn java_form_encoding_uses_utf8_uppercase_hex_and_its_original_safe_set() {
    assert_eq!(
        normalize("rose_中文+a b/?:,=_-.*~").unwrap(),
        "rose_%E4%B8%AD%E6%96%87+a+b%2F%3F:,%3D_-.*%7E"
    );
}

#[test]
fn signed_media_urls_never_enter_the_opaque_ticket_rewrite() {
    let input = "https://media.invalid/1000k/index.m3u8?token=a+b/c%2F&key=%2B";
    assert!(matches!(normalize(input).unwrap(), Cow::Borrowed(value) if value == input));
}

#[test]
fn percent_bytes_are_encoded_once_per_installed_invocation() {
    assert_eq!(
        normalize("CO4K_a+b%3A%2C%5F%2D").unwrap(),
        "CO4K_a+b%253A%252C%255F%252D"
    );
    let once = normalize("rose_a+b/c").unwrap().into_owned();
    assert_eq!(normalize(&once).unwrap(), "rose_a+b%252Fc");
}

#[test]
fn malformed_control_input_and_oversized_tickets_fail_without_echoing_input() {
    for input in [
        "CO4K_a+private\0/c",
        "rose_a+private\n/c",
        "other\u{85}private",
    ] {
        let error = normalize(input).unwrap_err().to_string();
        assert!(!error.contains("private"));
    }
    let oversized = format!("CO4K_{}+", "x".repeat(MAX_TICKET_BYTES));
    assert!(normalize(&oversized).is_err());
}

#[test]
fn bounded_worst_case_expansion_is_retained_without_truncation() {
    let input = format!("rose_+{}", "/".repeat(MAX_TICKET_BYTES - 6));
    let encoded = normalize(&input).unwrap();
    assert_eq!(encoded.len(), 6 + 3 * (MAX_TICKET_BYTES - 6));
    assert!(encoded.starts_with("rose_+%2F%2F"));
    assert!(encoded.ends_with("%2F"));
}

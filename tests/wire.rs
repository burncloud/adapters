use burncloud_adapters::{Dialect, Fault, Prepared, Usage};
use serde_json::{json, Value};
fn request() -> Value {
    json!({"model":"public","max_tokens":5,"messages":[
        {"role":"system","content":"sys"},{"role":"user","content":"first"},{"role":"assistant","content":"reply"},{"role":"user","content":"你好"}
    ]})
}
fn prepare(d: Dialect) -> Prepared {
    Prepared::new(
        d,
        "public",
        "version-1",
        8,
        &serde_json::to_vec(&request()).unwrap(),
    )
    .unwrap()
}
fn sample(d: Dialect) -> Value {
    match d {
        Dialect::Claude => {
            json!({"id":"id","type":"message","role":"assistant","model":"version-1","content":[{"type":"text","text":"好"}],
            "stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":4,"output_tokens":2,"cache_read_input_tokens":3,"cache_creation_input_tokens":0}})
        }
        Dialect::Gemini => {
            json!({"responseId":"id","modelVersion":"version-1","candidates":[{"content":{"role":"model","parts":[{"text":"好"}]},"index":0,"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":7,"cachedContentTokenCount":3,"candidatesTokenCount":2,"totalTokenCount":9}})
        }
        _ => {
            let mut v = json!({"id":"id","model":"version-1","object":"chat.completion","created":2,"choices":[{"index":0,"message":{"role":"assistant","content":"好"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}});
            if d == Dialect::DeepSeek {
                v["usage"]["prompt_cache_hit_tokens"] = json!(3);
                v["usage"]["prompt_cache_miss_tokens"] = json!(4);
            } else {
                v["usage"]["prompt_tokens_details"] = json!({"cached_tokens":3});
            }
            v
        }
    }
}
const ALL: [Dialect; 6] = [
    Dialect::Claude,
    Dialect::Gemini,
    Dialect::DeepSeek,
    Dialect::GlmChat,
    Dialect::QwenChat,
    Dialect::Compatible,
];
#[test]
fn request_roles_limits_routes_and_original_alias() {
    for d in ALL {
        let p = prepare(d);
        match d {
            Dialect::Claude => {
                assert_eq!(p.body()["system"], "sys");
                assert_eq!(p.body()["messages"][0]["content"], "first");
                assert_eq!(p.suffix(), "messages");
            }
            Dialect::Gemini => {
                assert_eq!(p.body()["systemInstruction"]["parts"][0]["text"], "sys");
                assert_eq!(p.body()["contents"][1]["role"], "model");
                assert_eq!(p.body()["generationConfig"]["maxOutputTokens"], 5);
                assert_eq!(p.suffix(), "models/version-1:generateContent");
            }
            _ => {
                assert_eq!(p.body()["messages"], request()["messages"]);
                assert_eq!(p.body()["model"], "version-1");
                assert_eq!(p.suffix(), "chat/completions");
            }
        }
        let reply = p
            .finish(200, &serde_json::to_vec(&sample(d)).unwrap())
            .unwrap();
        assert_eq!(
            reply.usage(),
            Usage {
                input: 4,
                cached: 3,
                output: 2
            }
        );
        assert_eq!(reply.chat()["model"], "public");
        assert_eq!(reply.chat()["usage"]["prompt_tokens"], 7);
        assert_eq!(
            reply.chat()["usage"]["prompt_tokens_details"]["cached_tokens"],
            3
        );
        assert_eq!(reply.chat()["choices"][0]["message"]["content"], "好");
    }
}
#[test]
fn unsupported_requests_never_downgrade() {
    for d in ALL {
        for (key, value) in [
            ("model", json!("wrong")),
            ("tools", json!([])),
            ("stream", json!(true)),
            ("temperature", json!(0.5)),
            ("max_tokens", json!(9)),
            ("messages", json!([])),
        ] {
            let mut v = request();
            v[key] = value;
            assert!(Prepared::new(d, "public", "v", 8, &serde_json::to_vec(&v).unwrap()).is_err());
        }
        assert!(Prepared::new(
            d,
            "public",
            "../other",
            8,
            &serde_json::to_vec(&request()).unwrap()
        )
        .is_err());
    }
}
fn invalid(d: Dialect, path: &str, value: Value) {
    let mut v = sample(d);
    *v.pointer_mut(path).unwrap() = value;
    assert!(prepare(d)
        .finish(200, &serde_json::to_vec(&v).unwrap())
        .is_err());
}
#[test]
fn ambiguous_or_inconsistent_meters_fail_closed() {
    invalid(
        Dialect::Claude,
        "/usage/cache_creation_input_tokens",
        json!(1),
    );
    invalid(Dialect::Claude, "/usage/input_tokens", json!(u64::MAX));
    invalid(
        Dialect::Gemini,
        "/usageMetadata/cachedContentTokenCount",
        json!(8),
    );
    invalid(
        Dialect::Gemini,
        "/candidates/0/finishReason",
        json!("SAFETY"),
    );
    invalid(
        Dialect::DeepSeek,
        "/usage/prompt_cache_miss_tokens",
        json!(7),
    );
    invalid(Dialect::GlmChat, "/usage/total_tokens", json!(10));
    invalid(Dialect::QwenChat, "/usage/prompt_tokens_details", json!({}));
    invalid(
        Dialect::Compatible,
        "/choices/0/finish_reason",
        json!("tool_calls"),
    );
    for d in ALL {
        invalid(
            d,
            if d == Dialect::Gemini {
                "/modelVersion"
            } else {
                "/model"
            },
            json!("wrong"),
        );
        let mut v = sample(d);
        v["error"] = json!({"code":9});
        assert!(prepare(d)
            .finish(200, &serde_json::to_vec(&v).unwrap())
            .is_err());
    }
}
#[test]
fn no_failover_after_downstream_headers() {
    for status in [400, 401, 408, 429, 500, 503, 599, 600] {
        let Err(e) = prepare(Dialect::Claude).finish(status, b"private upstream payload") else {
            panic!()
        };
        assert_eq!(e, Fault::Status(status));
        assert_eq!(e.may_switch(false), matches!(status, 429 | 500..=599));
        assert!(!e.may_switch(true));
    }
    for e in [Fault::Usage, Fault::Response, Fault::Request] {
        assert!(!e.may_switch(false));
    }
    for e in [Fault::Connect, Fault::Timeout] {
        assert!(e.may_switch(false));
        assert!(!e.may_switch(true));
    }
}

#[test]
fn arrays_cannot_impersonate_typed_objects() {
    for raw in [
        r#"["public",5,false,[{"role":"user","content":"hi"}]]"#,
        r#"{"model":"public","max_tokens":5,"messages":[["user","hi"]]}"#,
        r#"{"model":"public","model":"public","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}"#,
    ] {
        assert!(Prepared::new(Dialect::Compatible, "public", "v", 8, raw.as_bytes()).is_err());
    }
    let raw =
        br#"["id","chat.completion","version-1",2,[[0,["assistant","out"],"stop"]],[7,2,9,[3]]]"#;
    assert!(prepare(Dialect::Compatible).finish(200, raw).is_err());
    invalid(Dialect::Compatible, "/usage", json!([7, 2, 9, [3]]));
    invalid(
        Dialect::Compatible,
        "/usage/prompt_tokens_details",
        json!([3]),
    );
    invalid(
        Dialect::Compatible,
        "/choices/0/message",
        json!(["assistant", "text"]),
    );
    invalid(Dialect::Claude, "/content/0", json!(["text", "hello"]));
    invalid(Dialect::Claude, "/usage", json!([4, 3, 0, 2]));
    invalid(
        Dialect::Gemini,
        "/candidates/0/content/parts/0",
        json!(["text"]),
    );
    invalid(
        Dialect::Gemini,
        "/candidates/0/content",
        json!(["model",[{"text":"ok"}]]),
    );
    invalid(Dialect::DeepSeek, "/usage", json!([7, 2, 9, 3, 4]));
}

#[test]
fn categories_must_fit_database_and_duplicate_counts_are_rejected() {
    let v = sample(Dialect::Compatible);
    let raw = v.to_string().replace(
        "\"cached_tokens\":3",
        "\"cached_tokens\":0,\"cached_tokens\":3",
    );
    assert_ne!(raw, v.to_string());
    assert!(prepare(Dialect::Compatible)
        .finish(200, raw.as_bytes())
        .is_err());
    invalid(Dialect::Claude, "/usage/input_tokens", json!(1_u64 << 63));
    invalid(
        Dialect::Compatible,
        "/usage",
        json!({"prompt_tokens":u64::MAX-2,"completion_tokens":2,"total_tokens":u64::MAX,"prompt_tokens_details":{"cached_tokens":3}}),
    );
}

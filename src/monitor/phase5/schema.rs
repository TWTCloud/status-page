//! JSON schemas used by the execution and administration API boundaries.

use serde_json::{json, Map, Value};

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object", "additionalProperties":false, "properties":properties, "required":required})
}

fn nullable(schema: Value) -> Value {
    json!({"anyOf":[schema, {"type":"null"}]})
}

pub(crate) fn proxy(secret: &Value) -> Value {
    object(
        json!({
            "scheme":{"enum":["http", "https", "socks4", "socks4a", "socks5", "socks5h", "socks"]},
            "host":{"type":"string"}, "port":{"type":"integer", "minimum":1, "maximum":65535},
            "auth":nullable(object(json!({"username":secret, "password":secret}), &["username", "password"]))
        }),
        &["scheme", "host", "port"],
    )
}

pub(crate) fn specs(secret: &Value) -> [(&'static str, Value); 18] {
    let string = json!({"type":"string"});
    let boolean = json!({"type":"boolean"});
    let port = json!({"type":"integer", "minimum":1, "maximum":65535});
    let endpoint = object(json!({"host":string, "port":port}), &["host", "port"]);
    let scalar = json!({"type":["null", "boolean", "number", "string"]});
    let identifier = json!({"type":"string", "pattern":"^[A-Za-z_][A-Za-z_0-9]{0,62}$"});
    let equality = object(json!({"column":identifier, "value":scalar}), &["column", "value"]);
    let sql = object(
        json!({
            "relation":{"type":"string", "pattern":"^[A-Za-z_][A-Za-z_0-9]{0,62}(\\.[A-Za-z_][A-Za-z_0-9]{0,62})?$"},
            "column":identifier, "where_equal":nullable(equality)
        }),
        &["relation", "column"],
    );
    let mongo = object(
        json!({
            "collection":string, "where_equal":object(json!({"field":string, "value":scalar}), &["field", "value"])
        }),
        &["collection", "where_equal"],
    );
    let tls = json!({"oneOf":[
        object(json!({"mode":{"const":"plain"}}), &["mode"]),
        object(json!({"mode":{"const":"verified"}, "ca_pem":nullable(string.clone())}), &["mode"])
    ]});
    let credentials = nullable(secret.clone());
    let host_port = |mut properties: Map<String, Value>, mut required: Vec<&str>, default_port: Option<u16>| {
        properties.insert("host".into(), string.clone());
        let mut port = port.clone();
        if let Some(default) = default_port {
            port["default"] = json!(default);
        } else {
            required.push("port");
        }
        required.push("host");
        properties.insert("port".into(), port);
        object(Value::Object(properties), &required)
    };
    let sql_probe = |default_port| {
        host_port(json!({"database":string, "tls":tls, "username":credentials, "password":credentials, "read":nullable(sql.clone())})
            .as_object().unwrap().clone(), vec!["database", "tls"], Some(default_port))
    };
    [
        ("snmp", host_port(json!({"version":{"enum":["v1", "v2c", "v3"]}, "oid":string,
            "condition":{"oneOf":[
                object(json!({"operator":{"const":"equals"}, "value":scalar}), &["operator", "value"]),
                object(json!({"operator":{"const":"contains"}, "value":string}), &["operator", "value"]),
                object(json!({"operator":{"enum":["lt", "le", "gt", "ge"]}, "value":{"type":"number"}}), &["operator", "value"])
            ]}, "security":nullable(json!({"enum":["noAuthNoPriv", "authNoPriv", "authPriv"]})),
            "auth_protocol":nullable(json!({"enum":["sha256", "sha1"]})),
            "privacy_protocol":nullable(json!({"enum":["aes128-cfb"]})),
            "community":credentials, "security_name":credentials, "auth_passphrase":credentials, "privacy_passphrase":credentials
        }).as_object().unwrap().clone(), vec!["version", "oid", "condition"], Some(161))),
        ("mysql", sql_probe(3306)),
        ("postgres", sql_probe(5432)),
        ("sqlserver", sql_probe(1433)),
        ("mongodb", host_port(json!({"database":string, "auth_database":string, "tls":tls,
            "username":credentials, "password":credentials, "read":nullable(mongo)
        }).as_object().unwrap().clone(), vec!["database", "auth_database", "tls", "username", "password"], Some(27017))),
        ("redis", host_port(json!({"database":{"type":"integer", "minimum":0, "maximum":u32::MAX},
            "tls":tls, "username":credentials, "password":credentials, "key":nullable(string.clone())
        }).as_object().unwrap().clone(), vec!["tls"], Some(6379))),
        ("smtp", host_port(json!({"tls":{"enum":["plain", "starttls", "implicit_tls"]}}).as_object().unwrap().clone(), vec!["tls"], None)),
        ("grpc-keyword", object(json!({"address":endpoint, "service":string, "method":string, "tls":tls,
            "schema":{"oneOf":[
                object(json!({"format":{"const":"descriptor_set"}, "data":string}), &["format", "data"]),
                object(json!({"format":{"const":"proto_files"}, "files":{"type":"object", "additionalProperties":string}}), &["format", "files"])
            ]}, "keyword":string, "inverted":boolean, "request":secret, "authorization":credentials
        }), &["address", "service", "method", "tls", "schema", "keyword", "request"])),
        ("mqtt", host_port(json!({"tls":tls, "username":credentials, "password":credentials,
            "subscription":nullable(object(json!({"topic":string, "payload":string}), &["topic", "payload"]))
        }).as_object().unwrap().clone(), vec!["tls"], None)),
        ("rabbitmq", host_port(json!({"virtual_host":string, "tls":tls,
            "username":credentials, "password":credentials
        }).as_object().unwrap().clone(), vec!["virtual_host", "tls", "username", "password"], None)),
        ("kafka-producer", object(json!({"bootstrap":{"type":"array", "items":endpoint, "minItems":1, "maxItems":16},
            "topic":string, "partition":{"type":"integer", "minimum":0, "maximum":i32::MAX},
            "tls":tls, "username":credentials, "password":credentials
        }), &["bootstrap", "topic", "partition", "tls"])),
        ("radius", host_port(json!({"username":credentials, "password":credentials, "shared_secret":credentials})
            .as_object().unwrap().clone(), vec!["username", "password", "shared_secret"], Some(1812))),
        ("sip-options", host_port(json!({"uri":{"type":"string", "format":"uri"},
            "transport":{"enum":["udp", "tcp", "tls"]},
            "statuses":{"type":"array", "minItems":1, "maxItems":64, "items":{"type":"integer", "minimum":200, "maximum":699}}
        }).as_object().unwrap().clone(), vec!["uri", "transport"], None)),
        ("websocket-upgrade", object(json!({"url":{"type":"string", "format":"uri", "pattern":"^wss?://"},
            "query":credentials, "authorization":credentials, "subprotocol":nullable(string.clone())
        }), &["url"])),
        ("docker", object(json!({"container":{"type":"string", "pattern":"^[A-Za-z0-9][A-Za-z0-9_.-]{0,254}$"},
            "url":nullable(json!({"type":"string", "format":"uri", "pattern":"^https?://"}))
        }), &["container"])),
        ("game-server", host_port(json!({"protocol":{"enum":["minecraft", "source"]}})
            .as_object().unwrap().clone(), vec!["protocol"], None)),
        ("tailscale-ping", object(json!({"host":string}), &["host"])),
        ("globalping", object(json!({"measurement":{"enum":["ping", "http", "dns"]},
            "target":string, "location":string, "token":credentials
        }), &["measurement", "target", "location"])),
    ]
}

use super::*;
use serde_json::json;
use std::cell::RefCell;

fn document() -> Value {
    json!({
        "store": {
            "book": [
                {"category": "reference", "author": "Nigel Rees", "title": "Sayings of the Century",
                 "price": 8.95, "tags": ["a", "b"]},
                {"category": "fiction", "author": "Evelyn Waugh", "title": "Sword of Honour",
                 "price": 12.99, "tags": ["b"]},
                {"category": "fiction", "author": "Herman Melville", "title": "Moby Dick",
                 "price": 8.99, "isbn": "0-553-21311-3", "tags": []},
                {"category": "fiction", "author": "J. R. R. Tolkien", "title": "The Lord\r\nof the Rings",
                 "price": 22.99, "isbn": "0-395-19395-8", "in stock": null}
            ],
            "bicycle": {"color": "red", "price": 399, "electric": false}
        },
        "values": [1, 2, 3, 4, 5, 2.0, "3", null, true, [1, 2], {"a": 1}],
        "nested": [[1, [2, 3]], [4], []],
        "tags": ["b"],
        "limit": 3,
        "é": "ok",
        "a'b": "quoted",
        "empty": {},
        "nothing": null
    })
}

fn selected<'a>(path: &'a JsonPath, document: &'a Value) -> Vec<&'a Value> {
    let nodes = RefCell::new(Vec::new());
    let ended = path.any(document, MAX_STEPS, |_, node| {
        nodes.borrow_mut().push(node);
        Ok(false)
    });
    assert_eq!(ended, Ok(false));
    nodes.into_inner()
}

/// The nodes, whatever their order.
fn addresses(nodes: impl IntoIterator<Item = impl std::ops::Deref<Target = Value>>) -> Vec<usize> {
    let mut addresses: Vec<_> = nodes
        .into_iter()
        .map(|node| std::ptr::from_ref(&*node) as usize)
        .collect();
    addresses.sort_unstable();
    addresses
}

#[test]
fn selects_the_same_nodes_as_the_reference() {
    let document = document();
    let mut different = Vec::new();
    for text in [
        "$",
        "$.limit",
        "$.missing",
        "$.é",
        r#"$["é"]"#,
        r"$['\u00e9']",
        r"$['a\'b']",
        r#"$["a'b"]"#,
        "$ .values [ 0 , -1 ]",
        "$.values[0,0,0]",
        "$.values[-1]",
        "$.values[-12]",
        "$.values[40]",
        "$.limit[0]",
        "$.values.a",
        "$.*",
        "$[*]",
        "$.empty.*",
        "$..*",
        "$..*..*",
        "$..[0]",
        "$..[*,0]",
        "$..price",
        "$..['price','title']",
        "$..book[2].author",
        "$..book[-1:]",
        "$..book[:2].title",
        "$.values[1:4]",
        "$.values[ 1 : 8 : 3 ]",
        "$.values[::2]",
        "$.values[::-1]",
        "$.values[8:1:-2]",
        "$.values[-3:-1]",
        "$.values[-40:40]",
        "$.values[40:]",
        "$.values[:-40:-1]",
        "$.values[::0]",
        "$.nested[*][*]",
        "$..book[?@.isbn]",
        "$..book[?!@.isbn].title",
        "$..book[?! (@.isbn)].title",
        "$..book[?@['in stock']==null]",
        "$..book[?@.price<10]",
        "$..book[?@.price<10&&@.category=='fiction'].title",
        "$..book[?@.price < 9 || @.price > 20].title",
        "$..book[?(@.price < 9 || @.price > 20) && !(@.category == \"fiction\")].title",
        "$..book[?@.missing==@.other]",
        "$..book[?@.missing!=1]",
        "$..book[?@.missing<1]",
        "$..book[?@.tags==$.tags]",
        "$..book[?@.tags[0]=='b']",
        "$..book[?@.*]",
        "$..book[?@..[?@=='b']]",
        "$..[?@.price]",
        "$..[?@.color=='red'].electric",
        "$.values[?@==2]",
        "$.values[?@!=2]",
        "$.values[?@>=2]",
        "$.values[?@<=2.0e0]",
        "$.values[?@>-1.5]",
        "$.values[?@<'4']",
        "$.values[?@==$.limit]",
        "$.values[?@==null]",
        "$.values[?@==true]",
        "$.values[?@==false]",
        "$.values[?1==1]",
        "$.values[?@.a]",
        "$.store.bicycle[?@==399]",
        "$..[?length(@)==2]",
        "$..book[?length(@.title)>10].title",
        "$..book[?count(@.*)==5]",
        "$..book[?count(@..*) > length(@)]",
        "$..book[?value(@..color)=='red']",
        "$.store[?value(@..color)=='red']",
        "$..book[?value(@..tags)==$.tags]",
        "$..book[?match(@.category,'fic.*')].title",
        "$..book[?match(@.category,'fic')].title",
        "$..book[?!match(@.category,'fic.*')].title",
        "$..book[?search(@.title,'of')].title",
        "$..book[?search(@.title,'Lord.*of')].title",
        "$..book[?search(@.title,'^Moby|Rings$')].title",
        "$..book[?search(@.author,'(?i)TOLKIEN')].title",
        r"$..book[?search(@.title,'\\bof\\b')].title",
        r"$..book[?match(@.author,'\\p{Lu}\\w+ [^R]+')].title",
        "$..book[?search(@.price,'8')]",
        "$..book[?search(@.title,'')]",
        "$..book[?search(@.title,'[')]",
        "$..book[?search(@.title,$.tags[0])]",
        "$[?match(@,'ok')]",
    ] {
        let reference = serde_json_path::JsonPath::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        let path = JsonPath::parse(text).unwrap_or_else(|_| panic!("{text}"));
        if addresses(selected(&path, &document)) != addresses(reference.query(&document).all()) {
            different.push(text);
        }
    }
    assert!(different.is_empty(), "{different:#?}");
}

#[test]
fn refuses_what_the_reference_refuses() {
    for text in [
        "",
        "limit",
        "@.limit",
        " $.limit",
        "$.limit ",
        "$.",
        "$..",
        "$.1a",
        "$.[0]",
        "$[",
        "$[]",
        "$[0",
        "$[0,]",
        "$[1 2]",
        "$[01]",
        "$[-0]",
        "$[1.0]",
        "$[9007199254740992]",
        "$[::1 2]",
        "$['a]",
        r"$['\x']",
        r"$['\ud800']",
        r#"$['\"']"#,
        "$['\n']",
        "$[?]",
        "$[?true]",
        "$[?'a']",
        "$[?@.a==]",
        "$[?@.a=1]",
        "$[?@.a==01]",
        "$[?@.a==1.]",
        "$[?@.a==truest]",
        "$[?@.*==1]",
        "$[?@..a==1]",
        "$[?@[0,1]==1]",
        "$[?!@.a==1]",
        "$[?@.a&&]",
        "$[?@.a||]",
        "$[?@.a&@.b]",
        "$[?(@.a]",
        "$[?(@.a)==1]",
        "$[?length(@.a)]",
        "$[?length(@.*)==1]",
        "$[?count(@.a)]",
        "$[?count(1)==1]",
        "$[?value(@.a)]",
        "$[?match(@.a)]",
        "$[?match(@.a,'b','c')]",
        "$[?match(@.a,'b')==true]",
        "$[?unknown(@.a)]",
    ] {
        assert!(serde_json_path::JsonPath::parse(text).is_err(), "{text}");
        assert_eq!(JsonPath::parse(text).err(), Some(parser::Invalid), "{text}");
    }
}

#[test]
fn nesting_has_a_limit() {
    let parentheses = |levels: usize| format!("$[?{}@.a{}]", "(".repeat(levels), ")".repeat(levels));
    assert!(JsonPath::parse(&parentheses(20)).is_ok());
    for text in [
        parentheses(10_000),
        format!("$[?{}@.a", "(".repeat(10_000)),
        format!("${}@.a{}", "[?@".repeat(10_000), "]".repeat(10_000)),
        format!("$[?{}@.a{}==1]", "length(".repeat(10_000), ")".repeat(10_000)),
    ] {
        assert!(JsonPath::parse(&text).is_err());
    }
}

#[test]
fn evaluation_stops_at_the_limit() {
    let deep = |levels: usize| (0..levels).fold(json!(["a"]), |inner, _| json!([inner, "a"]));
    let patterns: Vec<_> = (0..100).map(|index| format!("a{{{index}}}")).collect();
    for (text, document) in [
        (format!("${}", "[0,0]".repeat(20)), deep(20)),
        (format!("$[{}0]", "0,".repeat(20_000)), json!([1])),
        (format!("${}", "..*".repeat(6)), deep(60)),
        ("$[?count($..*)==0]".into(), json!(vec![0; 200])),
        ("$[?$==$ && @==1]".into(), json!(vec![0; 200])),
        ("$[?@..[?@..[?@..[?@==1]]]]".into(), deep(60)),
        ("$[?length(@)==0]".into(), json!(vec!["a".repeat(100_000); 10])),
        ("$[?search(@,'(a|a|a|a)*b')]".into(), json!(["a".repeat(2_000)])),
        ("$[?match('b',@)]".into(), json!(patterns)),
    ] {
        let path = JsonPath::parse(&text).unwrap_or_else(|_| panic!("{text}"));
        assert_eq!(path.any(&document, 10_000, |_, _| Ok(false)), Err(TooCostly), "{text}");
    }
}

#[test]
fn large_patterns_are_refused() {
    let document = json!(["a"]);
    for pattern in ["(a{1000}){1000}".to_owned(), "a".repeat(MAX_PATTERN + 1)] {
        let path = JsonPath::parse(&format!("$[?match(@,'{pattern}')]")).unwrap();
        assert_eq!(path.any(&document, MAX_STEPS, |_, _| Ok(true)), Err(TooCostly));
    }
}

#[test]
fn a_large_response_fits_within_the_limit() {
    let items: Vec<_> = (0..20_000)
        .map(|id| json!({"id": id, "status": "operational", "tags": ["a", "b"], "size": 1.5}))
        .collect();
    let document = json!({ "components": items });
    for text in [
        "$..status",
        "$.components[?@.id==19999].status",
        "$..[?@.id==19999].status",
        "$.components[?match(@.status,'oper.*') && @.id==19999].status",
    ] {
        let path = JsonPath::parse(text).unwrap();
        assert_eq!(
            path.any(&document, MAX_STEPS, |_, node| Ok(node == "none")),
            Ok(false),
            "{text}"
        );
    }
}

/// RFC 9535 §2.3.5.2.2 and §2.3.3.2.2, where the reference selects nothing.
#[test]
fn follows_the_rfc_where_the_reference_does_not() {
    let document = json!([[1, 2], [2, 1]]);
    for (text, expected) in [
        ("$[?@[-1]==1]", vec![&document[1]]),
        ("$[?@.missing<=@.other]", vec![&document[0], &document[1]]),
    ] {
        let path = JsonPath::parse(text).unwrap();
        assert_eq!(selected(&path, &document), expected, "{text}");
    }
}

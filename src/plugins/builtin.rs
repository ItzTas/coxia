pub const BUILTINS: &[(&str, &str)] = &[
    (
        "background",
        include_str!("../../plugins/background/init.lua"),
    ),
    ("postgres", include_str!("../../plugins/postgres/init.lua")),
];

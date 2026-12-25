use std::{collections::BTreeSet, env, fs, path::PathBuf};

fn main() {
    const PREFIX: &str = "-- vmotter-query: ";
    let catalog =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../queries.sql");
    println!("cargo:rerun-if-changed={}", catalog.display());
    let database = match env::var("CARGO_PKG_NAME").unwrap().as_str() {
        "vmotter-control" => "postgresql",
        "vmotter-monitor" => "clickhouse",
        name => panic!("unknown SQL catalog consumer: {name}"),
    };

    let contents = fs::read_to_string(catalog).expect("read VMOtter SQL catalog");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut names = BTreeSet::new();
    let sections: Vec<_> = contents
        .split_inclusive('\n')
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line))
        })
        .filter_map(|(start, line)| {
            line.strip_prefix(PREFIX)
                .map(|header| (start, start + line.len(), header.trim_end()))
        })
        .collect();
    for (index, &(_, start, header)) in sections.iter().enumerate() {
        let end = sections
            .get(index + 1)
            .map_or(contents.len(), |next| next.0);
        let (dialect, name) = header
            .split_once('/')
            .expect("SQL section needs a database and name");
        assert!(
            matches!(dialect, "postgresql" | "clickhouse")
                && name.ends_with(".sql")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
                && names.insert((dialect, name))
                && start < end,
            "invalid SQL section: {header}"
        );
        if dialect == database {
            fs::write(output.join(name), &contents[start..end]).expect("write embedded SQL");
        }
    }
}

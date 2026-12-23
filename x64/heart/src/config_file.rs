//! lossless profile edits shared by the runtime, launcher and Windows Vulkan host.
pub fn edit_value(value: &toml::Value) -> toml_edit::Value {
    match value {
        toml::Value::String(text) => text.as_str().into(),
        toml::Value::Integer(number) => (*number).into(),
        toml::Value::Float(number) => (*number).into(),
        toml::Value::Boolean(flag) => (*flag).into(),
        toml::Value::Datetime(when) => when.to_string().into(),
        toml::Value::Array(items) => {
            toml_edit::Value::Array(items.iter().map(edit_value).collect())
        }
        toml::Value::Table(table) => {
            let mut inline = toml_edit::InlineTable::new();
            for (name, value) in table {
                inline.insert(name, edit_value(value));
            }
            toml_edit::Value::InlineTable(inline)
        }
    }
}

pub fn implicit() -> toml_edit::Item {
    let mut table = toml_edit::Table::new();
    table.set_implicit(true);
    toml_edit::Item::Table(table)
}

pub fn table_at<'a>(
    mut table: &'a mut dyn toml_edit::TableLike,
    tables: &[&str],
    create: bool,
) -> Result<Option<&'a mut dyn toml_edit::TableLike>, String> {
    for name in tables {
        if !table.contains_key(name) {
            if !create {
                return Ok(None);
            }
            table.insert(name, implicit());
            if !table.contains_key(name) {
                table.insert(
                    name,
                    toml_edit::Item::Value(toml_edit::Value::InlineTable(Default::default())),
                );
            }
        }
        table = table
            .get_mut(name)
            .and_then(toml_edit::Item::as_table_like_mut)
            .ok_or_else(|| format!("{name} is not a table"))?;
    }
    Ok(Some(table))
}

pub fn set_in(
    document: &mut toml_edit::DocumentMut,
    profile: Option<&str>,
    key: &str,
    value: Option<&toml::Value>,
) -> Result<(), String> {
    let path: Vec<&str> = profile
        .into_iter()
        .flat_map(|name| ["profile", name])
        .chain(key.split('.'))
        .collect();
    let (leaf, tables) = path.split_last().ok_or("an empty key")?;
    let Some(table) = table_at(document.as_table_mut(), tables, value.is_some())? else {
        return Ok(());
    };
    match value {
        Some(value) => {
            let mut updated = edit_value(value);
            if let Some(existing) = table.get(leaf).and_then(toml_edit::Item::as_value) {
                *updated.decor_mut() = existing.decor().clone();
            }
            table.insert(leaf, toml_edit::value(updated));
        }
        None => {
            table.remove(leaf);
        }
    }
    Ok(())
}

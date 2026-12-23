use syn::meta::ParseNestedMeta;

pub(super) fn refuse_repeated(seen: bool, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
  if seen {
    let key = meta.path.require_ident()?;
    Err(meta.error(format!("`{key}` is given twice")))
  } else {
    Ok(())
  }
}

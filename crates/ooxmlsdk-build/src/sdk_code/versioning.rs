pub fn is_post_office2007_version(version: &str) -> bool {
  matches!(
    version,
    "Office2010" | "Office2013" | "Office2016" | "Office2019" | "Office2021" | "Microsoft365"
  )
}

pub fn effective_version<'a>(left: &'a str, right: &'a str) -> &'a str {
  match (left, right) {
    ("", version) => version,
    (version, "") => version,
    (left, right) if left == right => left,
    (left, _) if is_post_office2007_version(left) => left,
    (_, right) if is_post_office2007_version(right) => right,
    (left, _) => left,
  }
}

pub fn common_choice_version<'a>(container_version: &'a str, variant_versions: &[&str]) -> &'a str {
  if is_post_office2007_version(container_version)
    || (!variant_versions.is_empty()
      && variant_versions
        .iter()
        .all(|version| is_post_office2007_version(version)))
  {
    "Microsoft365"
  } else {
    ""
  }
}

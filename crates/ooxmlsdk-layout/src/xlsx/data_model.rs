mod backup;
mod column;

use std::collections::BTreeMap;
use std::str::FromStr;

use ooxmlsdk::parts::extended_part::ExtendedPart;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::workbook_part::WorkbookPart;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::ConnectionExtensionChoice;
use ooxmlsdk::sdk::SdkPart;
use ooxmlsdk_formula::{LocalCube, LocalCubeColumn, LocalCubeSum, LocalCubeTable};
use roxmltree::{Document, Node};

use self::backup::{Backup, DIMENSION, FileGroup, MDX_SCRIPT};
use super::worksheet::CalcSheet;

const DATA_MODEL_RELATIONSHIP: &str =
  "http://schemas.openxmlformats.org/officeDocument/2006/relationships/powerPivotData";
const DATA_MODEL_CONTENT_TYPE: &str = "application/vnd.openxmlformats-officedocument.model+data";

pub(super) fn read_local_cube(
  package: &SpreadsheetDocument,
  workbook: &WorkbookPart,
  sheets: &[CalcSheet],
) -> Option<LocalCube> {
  let part = workbook
    .child_part_by_relationship_type::<_, ExtendedPart>(package, DATA_MODEL_RELATIONSHIP)?;
  if part.content_type(package) != Some(DATA_MODEL_CONTENT_TYPE)
    || !sheets
      .iter()
      .flat_map(|sheet| &sheet.rows)
      .flat_map(|row| &row.cells)
      .any(|cell| {
        cell.formula.as_ref().is_some_and(|formula| {
          formula
            .text
            .as_bytes()
            .windows(4)
            .any(|word| word.eq_ignore_ascii_case(b"CUBE"))
        })
      })
  {
    return None;
  }
  let connections = workbook
    .connections_part(package)?
    .root_element(package)
    .ok()?;
  let connections = connections
    .connection
    .iter()
    .filter_map(|connection| {
      if connection.deleted.is_some_and(bool::from) || connection.r#type != Some(5) {
        return None;
      }
      let extensions = connection.connection_extension_list.as_ref()?;
      let internal = extensions.connection_extension.iter().any(|extension| {
        match &extension.connection_extension_choice {
          Some(ConnectionExtensionChoice::X15Connection(model)) => {
            model.model.is_some_and(bool::from)
          }
          _ => false,
        }
      });
      internal.then_some(connection.name.as_ref()?).cloned()
    })
    .collect::<Vec<_>>();
  if connections.is_empty() {
    return None;
  }
  let data = part.try_data_bytes(package).ok()?;
  let mut cube = decode_model(&data)?;
  cube.connections = connections;
  Some(cube)
}

fn decode_model(data: &[u8]) -> Option<LocalCube> {
  let backup = Backup::open(data)?;
  let tables = backup
    .groups
    .iter()
    .filter(|group| group.class == DIMENSION)
    .filter_map(|group| read_table(&backup, group))
    .collect::<BTreeMap<_, _>>();
  if tables.is_empty() {
    return None;
  }
  let mut sums = BTreeMap::new();
  for group in backup
    .groups
    .iter()
    .filter(|group| group.class == MDX_SCRIPT)
  {
    for file in group
      .files
      .iter()
      .filter(|file| file.name.ends_with(".scr.xml"))
    {
      let bytes = backup.read(file)?;
      let doc = Document::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
      let script = child(child(doc.root_element(), "ObjectDefinition")?, "MdxScript")?;
      let commands = child(script, "Commands")?;
      for text in commands
        .children()
        .filter(|node| node.has_tag_name("Command"))
        .filter_map(|command| field(command, "Text"))
      {
        if let Some((name, measure)) = sum_measure(text)
          && matches!(
            tables
              .get(&measure.table)
              .and_then(|table| table.columns.get(&measure.column)),
            Some(LocalCubeColumn::Number(_))
          )
        {
          sums.insert(name, measure);
        }
      }
    }
  }
  Some(LocalCube {
    tables,
    sums,
    ..LocalCube::default()
  })
}

fn read_table(backup: &Backup<'_>, group: &FileGroup<'_>) -> Option<(String, LocalCubeTable)> {
  let dimension_file = group
    .files
    .iter()
    .find(|file| file.name.ends_with(".dim.xml"))?;
  let bytes = backup.read(dimension_file)?;
  let dimension_doc = Document::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
  let dimension = child(
    child(dimension_doc.root_element(), "ObjectDefinition")?,
    "Dimension",
  )?;
  if field(dimension, "ID")? != group.id {
    return None;
  }
  let name = field(dimension, "Name")?.to_owned();
  let all_member_caption = field(dimension, "AttributeAllMemberName")
    .unwrap_or("All")
    .to_owned();
  let attributes = child(dimension, "Attributes")?
    .children()
    .filter(|node| node.has_tag_name("Attribute"))
    .filter_map(|attribute| Some((field(attribute, "ID")?, field(attribute, "Name")?)))
    .collect::<BTreeMap<_, _>>();
  let table_file = group.files.iter().find(|file| {
    let Some((prefix, _version)) = file
      .name
      .strip_suffix(".tbl.xml")
      .and_then(|name| name.rsplit_once('.'))
    else {
      return false;
    };
    prefix == group.id
  })?;
  let bytes = backup.read(table_file)?;
  let storage = Document::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
  let table = storage.root_element();
  if table.attribute("class")? != "XMSimpleTable" || table.attribute("name")? != group.id {
    return None;
  }
  let columns = child(table, "Collections")?
    .children()
    .find(|node| node.has_tag_name("Collection") && field(*node, "Name") == Some("Columns"))?;
  let columns = columns
    .children()
    .filter(|node| node.has_tag_name("XMObject") && node.attribute("class") == Some("XMRawColumn"))
    .filter_map(|column| {
      let id = column.attribute("name")?;
      let name = attributes.get(id)?.to_string();
      Some((name, column::read_column(backup, group, column)?))
    })
    .collect::<BTreeMap<_, _>>();
  (!columns.is_empty()).then_some((
    name,
    LocalCubeTable {
      all_member_caption,
      columns,
    },
  ))
}

fn sum_measure(mut command: &str) -> Option<(String, LocalCubeSum)> {
  command = command.trim_start();
  while command.starts_with("--") {
    command = command.split_once('\n')?.1.trim_start();
  }
  let mut measure = command.strip_prefix("CREATE MEASURE ")?.trim_start();
  quoted(&mut measure, '[', ']')?;
  measure = measure.strip_prefix('.')?;
  let table = quoted(&mut measure, '\'', '\'')?;
  let name = quoted(&mut measure, '[', ']')?;
  let expression = measure.trim_start().strip_prefix('=')?.trim();
  let expression = expression.strip_suffix(';')?.trim_end();
  let sum = expression.get(..3)?;
  if !sum.eq_ignore_ascii_case("SUM") {
    return None;
  }
  let mut argument = expression
    .get(3..)?
    .trim_start()
    .strip_prefix('(')?
    .strip_suffix(')')?
    .trim();
  if argument.starts_with('\'') && quoted(&mut argument, '\'', '\'')? != table {
    return None;
  }
  let column = quoted(&mut argument, '[', ']')?;
  argument
    .is_empty()
    .then_some((name, LocalCubeSum { table, column }))
}

fn quoted(input: &mut &str, open: char, close: char) -> Option<String> {
  let mut rest = input.strip_prefix(open)?;
  let mut value = String::new();
  loop {
    let (prefix, suffix) = rest.split_once(close)?;
    value.push_str(prefix);
    if let Some(suffix) = suffix.strip_prefix(close) {
      value.push(close);
      rest = suffix;
    } else {
      *input = suffix;
      return Some(value);
    }
  }
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
  node.children().find(|child| child.has_tag_name(name))
}

fn field<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
  child(node, name)?.text()
}

fn number<T: FromStr>(node: Node<'_, '_>, name: &str) -> Option<T> {
  field(node, name)?.parse().ok()
}

fn property<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
  field(child(node, "Properties")?, name)
}

fn named_object<'a, 'input>(
  node: Node<'a, 'input>,
  container: &str,
  kind: &str,
  name: &str,
) -> Option<Node<'a, 'input>> {
  let entry = child(node, container)?
    .children()
    .find(|node| node.has_tag_name(kind) && field(*node, "Name") == Some(name))?;
  child(entry, "XMObject")
}

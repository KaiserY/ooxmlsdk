use std::env;
use std::fs::{self, File};
use std::path::Path;

use ooxmlsdk_pdf::{
  PdfOptions, convert_doc, convert_docx, convert_ppt, convert_pptx, convert_xls, convert_xlsx,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let mut args = env::args_os().skip(1);
  let (Some(input), Some(output), None) = (args.next(), args.next(), args.next()) else {
    return Err("usage: office_to_pdf <input> <output.pdf>".into());
  };

  let extension = Path::new(&input)
    .extension()
    .and_then(|value| value.to_str())
    .unwrap_or_default()
    .to_ascii_lowercase();
  let file = File::open(input)?;
  let options = PdfOptions::default();
  let pdf = match extension.as_str() {
    "docx" | "docm" | "dotx" | "dotm" => convert_docx(file, options)?,
    "xlsx" | "xlsm" | "xltx" | "xltm" => convert_xlsx(file, options)?,
    "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => convert_pptx(file, options)?,
    "doc" | "dot" => convert_doc(file, options)?,
    "xls" | "xlt" => convert_xls(file, options)?,
    "ppt" | "pps" | "pot" => convert_ppt(file, options)?,
    _ => return Err("unsupported Office file extension".into()),
  };
  fs::write(output, pdf)?;
  Ok(())
}

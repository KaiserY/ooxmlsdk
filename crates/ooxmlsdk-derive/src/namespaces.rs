//
// -----------------------------------------------------------------------------
//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY THIS FILE MANUALLY.
// -----------------------------------------------------------------------------
//

pub(crate) struct Namespace {
  pub(crate) uri: &'static str,
  pub(crate) variant: &'static str,
}
pub(crate) fn by_prefix(prefix: &str) -> Option<Namespace> {
  let (uri, variant) = match prefix {
    "a" => ("http://schemas.openxmlformats.org/drawingml/2006/main", "A"),
    "a14" => (
      "http://schemas.microsoft.com/office/drawing/2010/main",
      "A14",
    ),
    "a15" => (
      "http://schemas.microsoft.com/office/drawing/2012/main",
      "A15",
    ),
    "a16" => (
      "http://schemas.microsoft.com/office/drawing/2014/main",
      "A16",
    ),
    "a1611" => (
      "http://schemas.microsoft.com/office/drawing/2016/11/main",
      "A1611",
    ),
    "a3danim" => (
      "http://schemas.microsoft.com/office/drawing/2018/animation/model3d",
      "A3danim",
    ),
    "aanim" => (
      "http://schemas.microsoft.com/office/drawing/2018/animation",
      "Aanim",
    ),
    "ac" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/characteristics",
      "Ac",
    ),
    "aclsh" => (
      "http://schemas.microsoft.com/office/drawing/2020/classificationShape",
      "Aclsh",
    ),
    "adec" => (
      "http://schemas.microsoft.com/office/drawing/2017/decorative",
      "Adec",
    ),
    "ahyp" => (
      "http://schemas.microsoft.com/office/drawing/2018/hyperlinkcolor",
      "Ahyp",
    ),
    "aif" => (
      "http://schemas.microsoft.com/office/drawing/2022/imageformula",
      "Aif",
    ),
    "aink" => (
      "http://schemas.microsoft.com/office/drawing/2016/ink",
      "Aink",
    ),
    "alf" => (
      "http://schemas.microsoft.com/office/drawing/2021/livefeed",
      "Alf",
    ),
    "am3d" => (
      "http://schemas.microsoft.com/office/drawing/2017/model3d",
      "Am3d",
    ),
    "aoe" => (
      "http://schemas.microsoft.com/office/drawing/2021/oembed",
      "Aoe",
    ),
    "ap" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties",
      "Ap",
    ),
    "ask" => (
      "http://schemas.microsoft.com/office/drawing/2018/sketchyshapes",
      "Ask",
    ),
    "asl" => (
      "http://schemas.microsoft.com/office/drawing/2021/scriptlink",
      "Asl",
    ),
    "asvg" => (
      "http://schemas.microsoft.com/office/drawing/2016/SVG/main",
      "Asvg",
    ),
    "ax" => ("http://schemas.microsoft.com/office/2006/activeX", "Ax"),
    "b" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/bibliography",
      "B",
    ),
    "c" => (
      "http://schemas.openxmlformats.org/drawingml/2006/chart",
      "C",
    ),
    "c14" => (
      "http://schemas.microsoft.com/office/drawing/2007/8/2/chart",
      "C14",
    ),
    "c15" => (
      "http://schemas.microsoft.com/office/drawing/2012/chart",
      "C15",
    ),
    "c16" => (
      "http://schemas.microsoft.com/office/drawing/2014/chart",
      "C16",
    ),
    "c16ac" => (
      "http://schemas.microsoft.com/office/drawing/2014/chart/ac",
      "C16ac",
    ),
    "c16r3" => (
      "http://schemas.microsoft.com/office/drawing/2017/03/chart",
      "C16r3",
    ),
    "cdip" => (
      "http://schemas.microsoft.com/office/2006/customDocumentInformationPanel",
      "Cdip",
    ),
    "cdr" => (
      "http://schemas.openxmlformats.org/drawingml/2006/chartDrawing",
      "Cdr",
    ),
    "cdr14" => (
      "http://schemas.microsoft.com/office/drawing/2010/chartDrawing",
      "Cdr14",
    ),
    "clbl" => (
      "http://schemas.microsoft.com/office/2020/mipLabelMetadata",
      "Clbl",
    ),
    "com14" => (
      "http://schemas.microsoft.com/office/drawing/2010/compatibility",
      "Com14",
    ),
    "comp" => (
      "http://schemas.openxmlformats.org/drawingml/2006/compatibility",
      "Comp",
    ),
    "cp" => (
      "http://schemas.openxmlformats.org/package/2006/metadata/core-properties",
      "Cp",
    ),
    "cppr" => (
      "http://schemas.microsoft.com/office/2006/coverPageProps",
      "Cppr",
    ),
    "cr" => (
      "http://schemas.microsoft.com/office/comments/2020/reactions",
      "Cr",
    ),
    "cs" => (
      "http://schemas.microsoft.com/office/drawing/2012/chartStyle",
      "Cs",
    ),
    "ct" => (
      "http://schemas.microsoft.com/office/2006/metadata/contentType",
      "Ct",
    ),
    "cx" => (
      "http://schemas.microsoft.com/office/drawing/2014/chartex",
      "Cx",
    ),
    "dc" => ("http://purl.org/dc/elements/1.1/", "Dc"),
    "dcterms" => ("http://purl.org/dc/terms/", "Dcterms"),
    "dgm" => (
      "http://schemas.openxmlformats.org/drawingml/2006/diagram",
      "Dgm",
    ),
    "dgm14" => (
      "http://schemas.microsoft.com/office/drawing/2010/diagram",
      "Dgm14",
    ),
    "dgm1611" => (
      "http://schemas.microsoft.com/office/drawing/2016/11/diagram",
      "Dgm1611",
    ),
    "dgm1612" => (
      "http://schemas.microsoft.com/office/drawing/2016/12/diagram",
      "Dgm1612",
    ),
    "ds" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/customXml",
      "Ds",
    ),
    "dsp" => (
      "http://schemas.microsoft.com/office/drawing/2008/diagram",
      "Dsp",
    ),
    "emma" => ("http://www.w3.org/2003/04/emma", "Emma"),
    "inkml" => ("http://www.w3.org/2003/InkML", "Inkml"),
    "lc" => (
      "http://schemas.openxmlformats.org/drawingml/2006/lockedCanvas",
      "Lc",
    ),
    "lp" => (
      "http://schemas.microsoft.com/office/2006/metadata/longProperties",
      "Lp",
    ),
    "m" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/math",
      "M",
    ),
    "ma" => (
      "http://schemas.microsoft.com/office/2006/metadata/properties/metaAttributes",
      "Ma",
    ),
    "mc" => (
      "http://schemas.openxmlformats.org/markup-compatibility/2006",
      "Mc",
    ),
    "md" => (
      "http://schemas.microsoft.com/office/office/2011/9/metroDictionary",
      "Md",
    ),
    "msink" => ("http://schemas.microsoft.com/ink/2010/main", "Msink"),
    "mso" => (
      "http://schemas.microsoft.com/office/2006/01/customui",
      "Mso",
    ),
    "mso14" => (
      "http://schemas.microsoft.com/office/2009/07/customui",
      "Mso14",
    ),
    "ntns" => (
      "http://schemas.microsoft.com/office/2006/metadata/customXsn",
      "Ntns",
    ),
    "o" => ("urn:schemas-microsoft-com:office:office", "O"),
    "oac" => (
      "http://schemas.microsoft.com/office/drawing/2013/main/command",
      "Oac",
    ),
    "oel" => ("http://schemas.microsoft.com/office/2019/extlst", "Oel"),
    "op" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties",
      "Op",
    ),
    "p" => (
      "http://schemas.openxmlformats.org/presentationml/2006/main",
      "P",
    ),
    "p14" => (
      "http://schemas.microsoft.com/office/powerpoint/2010/main",
      "P14",
    ),
    "p15" => (
      "http://schemas.microsoft.com/office/powerpoint/2012/main",
      "P15",
    ),
    "p16" => (
      "http://schemas.microsoft.com/office/powerpoint/2015/main",
      "P16",
    ),
    "p1710" => (
      "http://schemas.microsoft.com/office/powerpoint/2017/10/main",
      "P1710",
    ),
    "p173" => (
      "http://schemas.microsoft.com/office/powerpoint/2017/3/main",
      "P173",
    ),
    "p184" => (
      "http://schemas.microsoft.com/office/powerpoint/2018/4/main",
      "P184",
    ),
    "p188" => (
      "http://schemas.microsoft.com/office/powerpoint/2018/8/main",
      "P188",
    ),
    "p1912" => (
      "http://schemas.microsoft.com/office/powerpoint/2019/12/main",
      "P1912",
    ),
    "p202" => (
      "http://schemas.microsoft.com/office/powerpoint/2020/02/main",
      "P202",
    ),
    "p216" => (
      "http://schemas.microsoft.com/office/powerpoint/2021/06/main",
      "P216",
    ),
    "p223" => (
      "http://schemas.microsoft.com/office/powerpoint/2022/03/main",
      "P223",
    ),
    "p228" => (
      "http://schemas.microsoft.com/office/powerpoint/2022/08/main",
      "P228",
    ),
    "p232" => (
      "http://schemas.microsoft.com/office/powerpoint/2023/02/main",
      "P232",
    ),
    "pRoam" => (
      "http://schemas.microsoft.com/office/powerpoint/2012/roamingSettings",
      "PRoam",
    ),
    "packaging" => (
      "http://schemas.microsoft.com/office/internal/2007/ofapi/packaging",
      "Packaging",
    ),
    "pav" => (
      "http://schemas.microsoft.com/office/2007/6/19/audiovideo",
      "Pav",
    ),
    "pc" => (
      "http://schemas.microsoft.com/office/powerpoint/2013/main/command",
      "Pc",
    ),
    "pc2" => (
      "http://schemas.microsoft.com/office/powerpoint/2019/9/main/command",
      "Pc2",
    ),
    "pc226" => (
      "http://schemas.microsoft.com/office/powerpoint/2022/06/main/command",
      "Pc226",
    ),
    "pct" => (
      "http://schemas.openxmlformats.org/package/2006/content-types",
      "Pct",
    ),
    "pic" => (
      "http://schemas.openxmlformats.org/drawingml/2006/picture",
      "Pic",
    ),
    "pic14" => (
      "http://schemas.microsoft.com/office/drawing/2010/picture",
      "Pic14",
    ),
    "pj15" => ("http://schemas.microsoft.com/projectml/2012/main", "Pj15"),
    "pvml" => ("urn:schemas-microsoft-com:office:powerpoint", "Pvml"),
    "r" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
      "R",
    ),
    "sl" => (
      "http://schemas.openxmlformats.org/schemaLibrary/2006/main",
      "Sl",
    ),
    "sle" => (
      "http://schemas.microsoft.com/office/drawing/2010/slicer",
      "Sle",
    ),
    "t" => (
      "http://schemas.microsoft.com/office/tasks/2019/documenttasks",
      "T",
    ),
    "thm15" => (
      "http://schemas.microsoft.com/office/thememl/2012/main",
      "Thm15",
    ),
    "tsle" => (
      "http://schemas.microsoft.com/office/drawing/2012/timeslicer",
      "Tsle",
    ),
    "v" => ("urn:schemas-microsoft-com:vml", "V"),
    "visio" => (
      "http://schemas.microsoft.com/office/visio/2012/main",
      "Visio",
    ),
    "vt" => (
      "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes",
      "Vt",
    ),
    "w" => (
      "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
      "W",
    ),
    "w10" => ("urn:schemas-microsoft-com:office:word", "W10"),
    "w14" => (
      "http://schemas.microsoft.com/office/word/2010/wordml",
      "W14",
    ),
    "w15" => (
      "http://schemas.microsoft.com/office/word/2012/wordml",
      "W15",
    ),
    "w16cex" => (
      "http://schemas.microsoft.com/office/word/2018/wordml/cex",
      "W16cex",
    ),
    "w16cid" => (
      "http://schemas.microsoft.com/office/word/2016/wordml/cid",
      "W16cid",
    ),
    "w16cur" => (
      "http://schemas.microsoft.com/office/word/2018/wordml",
      "W16cur",
    ),
    "w16du" => (
      "http://schemas.microsoft.com/office/word/2023/wordml/word16du",
      "W16du",
    ),
    "w16sdtdh" => (
      "http://schemas.microsoft.com/office/word/2020/wordml/sdtdatahash",
      "W16sdtdh",
    ),
    "w16sdtfl" => (
      "http://schemas.microsoft.com/office/word/2024/wordml/sdtformatlock",
      "W16sdtfl",
    ),
    "w16se" => (
      "http://schemas.microsoft.com/office/word/2015/wordml/symex",
      "W16se",
    ),
    "we" => (
      "http://schemas.microsoft.com/office/webextensions/webextension/2010/11",
      "We",
    ),
    "wetp" => (
      "http://schemas.microsoft.com/office/webextensions/taskpanes/2010/11",
      "Wetp",
    ),
    "wne" => (
      "http://schemas.microsoft.com/office/word/2006/wordml",
      "Wne",
    ),
    "woe" => (
      "http://schemas.microsoft.com/office/word/2020/oembed",
      "Woe",
    ),
    "wp" => (
      "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
      "Wp",
    ),
    "wp14" => (
      "http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing",
      "Wp14",
    ),
    "wp15" => (
      "http://schemas.microsoft.com/office/word/2012/wordprocessingDrawing",
      "Wp15",
    ),
    "wpc" => (
      "http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas",
      "Wpc",
    ),
    "wpg" => (
      "http://schemas.microsoft.com/office/word/2010/wordprocessingGroup",
      "Wpg",
    ),
    "wps" => (
      "http://schemas.microsoft.com/office/word/2010/wordprocessingShape",
      "Wps",
    ),
    "x" => (
      "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
      "X",
    ),
    "x12ac" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2011/1/ac",
      "X12ac",
    ),
    "x14" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2009/9/main",
      "X14",
    ),
    "x14ac" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac",
      "X14ac",
    ),
    "x15" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2010/11/main",
      "X15",
    ),
    "x15ac" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac",
      "X15ac",
    ),
    "x16" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2014/11/main",
      "X16",
    ),
    "x16r2" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2015/02/main",
      "X16r2",
    ),
    "x16r3" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2018/08/main",
      "X16r3",
    ),
    "xcalcf" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2018/calcfeatures",
      "Xcalcf",
    ),
    "xda" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2017/dynamicarray",
      "Xda",
    ),
    "xdr" => (
      "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing",
      "Xdr",
    ),
    "xdr14" => (
      "http://schemas.microsoft.com/office/excel/2010/spreadsheetDrawing",
      "Xdr14",
    ),
    "xfpb" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2022/featurepropertybag",
      "Xfpb",
    ),
    "xlPr" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/01/main",
      "XlPr",
    ),
    "xlecs" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2023/externalCodeService",
      "Xlecs",
    ),
    "xlecs2" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2025/externalCodeService2",
      "Xlecs2",
    ),
    "xlmsforms" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2023/msForms",
      "Xlmsforms",
    ),
    "xlpar" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2024/pivotAutoRefresh",
      "Xlpar",
    ),
    "xlpcalc" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2023/pivot2023Calculation",
      "Xlpcalc",
    ),
    "xlpda" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2024/pivotDynamicArrays",
      "Xlpda",
    ),
    "xlpds" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2025/pivotDataSource",
      "Xlpds",
    ),
    "xlrd" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2017/richdata",
      "Xlrd",
    ),
    "xlrd2" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2017/richdata2",
      "Xlrd2",
    ),
    "xlrdwi" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2020/richdatawebimage",
      "Xlrdwi",
    ),
    "xlrvr" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2020/richvaluerefresh",
      "Xlrvr",
    ),
    "xlrvrel" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2022/richvaluerel",
      "Xlrvrel",
    ),
    "xltc" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments",
      "Xltc",
    ),
    "xltc2" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2020/threadedcomments2",
      "Xltc2",
    ),
    "xlwcv" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2024/workbookCompatibilityVersion",
      "Xlwcv",
    ),
    "xml" => ("http://www.w3.org/XML/1998/namespace", "Xml"),
    "xne" => ("http://schemas.microsoft.com/office/excel/2006/main", "Xne"),
    "xnsv" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2019/namedsheetviews",
      "Xnsv",
    ),
    "xpdl" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/pivotdefaultlayout",
      "Xpdl",
    ),
    "xprd" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2022/pivotRichData",
      "Xprd",
    ),
    "xr" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2014/revision",
      "Xr",
    ),
    "xr10" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/revision10",
      "Xr10",
    ),
    "xr16" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2017/revision16",
      "Xr16",
    ),
    "xr2" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2015/revision2",
      "Xr2",
    ),
    "xr3" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/revision3",
      "Xr3",
    ),
    "xr5" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/revision5",
      "Xr5",
    ),
    "xr6" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/revision6",
      "Xr6",
    ),
    "xr9" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2016/revision9",
      "Xr9",
    ),
    "xsd" => ("http://www.w3.org/2001/XMLSchema", "Xsd"),
    "xvml" => ("urn:schemas-microsoft-com:office:excel", "Xvml"),
    "xxdsv" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2023/dataSourceVersioning",
      "Xxdsv",
    ),
    "xxl21" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2021/extlinks2021",
      "Xxl21",
    ),
    "xxlnp" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2019/extlinksprops",
      "Xxlnp",
    ),
    "xxpim" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2020/pivotNov2020",
      "Xxpim",
    ),
    "xxpvi" => (
      "http://schemas.microsoft.com/office/spreadsheetml/2022/pivotVersionInfo",
      "Xxpvi",
    ),
    "xsi" => ("http://www.w3.org/2001/XMLSchema-instance", "Xsi"),
    "cx1" => (
      "http://schemas.microsoft.com/office/drawing/2015/9/8/chartex",
      "Cx1",
    ),
    "cx2" => (
      "http://schemas.microsoft.com/office/drawing/2015/10/21/chartex",
      "Cx2",
    ),
    "cx3" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/9/chartex",
      "Cx3",
    ),
    "cx4" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/10/chartex",
      "Cx4",
    ),
    "cx5" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/11/chartex",
      "Cx5",
    ),
    "cx6" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/12/chartex",
      "Cx6",
    ),
    "cx7" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/13/chartex",
      "Cx7",
    ),
    "cx8" => (
      "http://schemas.microsoft.com/office/drawing/2016/5/14/chartex",
      "Cx8",
    ),
    "wpi" => (
      "http://schemas.microsoft.com/office/word/2010/wordprocessingInk",
      "Wpi",
    ),
    "w16" => (
      "http://schemas.microsoft.com/office/word/2018/wordml",
      "W16",
    ),
    "ve" => (
      "http://schemas.openxmlformats.org/markup-compatibility/2006",
      "Ve",
    ),
    "hs" => ("http://schemas.haansoft.com/office/spreadsheet/8.0", "Hs"),
    _ => return None,
  };
  Some(Namespace { uri, variant })
}

//
// -----------------------------------------------------------------------------
//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY THIS FILE MANUALLY.
// -----------------------------------------------------------------------------
//

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ValueKind {
  String,
  Base64Binary,
  DateTime,
  Decimal,
  HexBinary,
  Enum,
  U8,
  I8,
  U16,
  I16,
  U32,
  I32,
  U64,
  I64,
  F32,
  F64,
  UniversalMeasure,
  HyphenationZone,
  TwipsMeasure,
  SignedTwipsMeasure,
  HpsMeasure,
  SignedHpsMeasure,
  Coordinate,
  Coordinate32,
  DecimalNumberOrPercent,
  DrawingmlPercentage,
  TextPoint,
  TextBulletSize,
  MeasurementOrPercent,
}
impl ValueKind {
  pub(crate) const fn canonical_type_name(self) -> &'static str {
    match self {
      Self::String => "StringValue",
      Self::Base64Binary => "Base64BinaryValue",
      Self::DateTime => "DateTimeValue",
      Self::Decimal => "DecimalValue",
      Self::HexBinary => "HexBinaryValue",
      Self::Enum => "__SdkEnum",
      Self::U8 => "ByteValue",
      Self::I8 => "SByteValue",
      Self::U16 => "UInt16Value",
      Self::I16 => "Int16Value",
      Self::U32 => "UInt32Value",
      Self::I32 => "Int32Value",
      Self::U64 => "UInt64Value",
      Self::I64 => "Int64Value",
      Self::F32 => "SingleValue",
      Self::F64 => "DoubleValue",
      Self::UniversalMeasure => "UniversalMeasureValue",
      Self::HyphenationZone => "HyphenationZoneValue",
      Self::TwipsMeasure => "TwipsMeasureValue",
      Self::SignedTwipsMeasure => "SignedTwipsMeasureValue",
      Self::HpsMeasure => "HpsMeasureValue",
      Self::SignedHpsMeasure => "SignedHpsMeasureValue",
      Self::Coordinate => "CoordinateValue",
      Self::Coordinate32 => "Coordinate32Value",
      Self::DecimalNumberOrPercent => "DecimalNumberOrPercentValue",
      Self::DrawingmlPercentage => "DrawingmlPercentageValue",
      Self::TextPoint => "TextPointValue",
      Self::TextBulletSize => "TextBulletSizeValue",
      Self::MeasurementOrPercent => "MeasurementOrPercentValue",
    }
  }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ValueShape {
  pub(crate) kind: ValueKind,
  pub(crate) list: bool,
}
fn kind_by_type_name(name: &str) -> Option<ValueKind> {
  match name {
    "AbbreviatedCaseNumber" => Some(ValueKind::String),
    "AbsolutePositionTabAlignmentValues" => Some(ValueKind::Enum),
    "AbsolutePositionTabLeaderCharValues" => Some(ValueKind::Enum),
    "AbsolutePositionTabPositioningBaseValues" => Some(ValueKind::Enum),
    "AcceleratorPrimary" => Some(ValueKind::U8),
    "AcceleratorSecondary" => Some(ValueKind::U8),
    "AdjustType" => Some(ValueKind::Enum),
    "AdjustTypeExt" => Some(ValueKind::Enum),
    "AggregationType" => Some(ValueKind::Enum),
    "AlbumTitle" => Some(ValueKind::String),
    "AlgorithmValues" => Some(ValueKind::Enum),
    "AlignmentValues" => Some(ValueKind::Enum),
    "AllocationMethodValues" => Some(ValueKind::Enum),
    "AlternateNames" => Some(ValueKind::String),
    "Anchor" => Some(ValueKind::String),
    "AnchorPointValues" => Some(ValueKind::Enum),
    "AngleValues" => Some(ValueKind::Enum),
    "AnimateBehaviorCalculateModeValues" => Some(ValueKind::Enum),
    "AnimateBehaviorValues" => Some(ValueKind::Enum),
    "AnimateColorDirectionValues" => Some(ValueKind::Enum),
    "AnimateColorSpaceValues" => Some(ValueKind::Enum),
    "AnimateEffectTransitionValues" => Some(ValueKind::Enum),
    "AnimateMotionBehaviorOriginValues" => Some(ValueKind::Enum),
    "AnimateMotionPathEditModeValues" => Some(ValueKind::Enum),
    "AnimateOneByOneValues" => Some(ValueKind::Enum),
    "AnimationBuildValues" => Some(ValueKind::Enum),
    "AnimationChartOnlyBuildValues" => Some(ValueKind::Enum),
    "AnimationDiagramOnlyBuildValues" => Some(ValueKind::Enum),
    "AnimationLevelStringValues" => Some(ValueKind::Enum),
    "Application" => Some(ValueKind::String),
    "ApplicationVersion" => Some(ValueKind::String),
    "ArrayBaseValues" => Some(ValueKind::Enum),
    "ArrayValueType" => Some(ValueKind::Enum),
    "ArrowheadStyleValues" => Some(ValueKind::Enum),
    "AttachedToolbars" => Some(ValueKind::Base64Binary),
    "AttributeName" => Some(ValueKind::String),
    "AutoFill" => Some(ValueKind::Enum),
    "AutoLine" => Some(ValueKind::Enum),
    "AutoScaleFont" => Some(ValueKind::Enum),
    "AutoSizePicture" => Some(ValueKind::Enum),
    "AutoTextRotationValues" => Some(ValueKind::Enum),
    "AutomaticColorValues" => Some(ValueKind::Enum),
    "AxisId" => Some(ValueKind::U32),
    "AxisPositionValues" => Some(ValueKind::Enum),
    "AxisUnit" => Some(ValueKind::Enum),
    "AxisValues" => Some(ValueKind::Enum),
    "BarDirectionValues" => Some(ValueKind::Enum),
    "BarGroupingValues" => Some(ValueKind::Enum),
    "Base64BinaryValue" => Some(ValueKind::Base64Binary),
    "BehaviorAccumulateValues" => Some(ValueKind::Enum),
    "BehaviorAdditiveValues" => Some(ValueKind::Enum),
    "BehaviorOverrideValues" => Some(ValueKind::Enum),
    "BehaviorTransformValues" => Some(ValueKind::Enum),
    "BendPointValues" => Some(ValueKind::Enum),
    "BevelPresetTypeValues" => Some(ValueKind::Enum),
    "BevelPresetValues" => Some(ValueKind::Enum),
    "BinCountXsdunsignedInt" => Some(ValueKind::U32),
    "BlackAndWhiteModeValues" => Some(ValueKind::Enum),
    "BlackWhiteModeValues" => Some(ValueKind::Enum),
    "BlendModeValues" => Some(ValueKind::Enum),
    "BlipCompressionValues" => Some(ValueKind::Enum),
    "BookTitle" => Some(ValueKind::String),
    "BoolOperatorValues" => Some(ValueKind::Enum),
    "Boolean" => Some(ValueKind::Enum),
    "BooleanEntryWithBlankValues" => Some(ValueKind::Enum),
    "BooleanStyleValues" => Some(ValueKind::Enum),
    "BooleanValue" => Some(ValueKind::Enum),
    "BooleanValues" => Some(ValueKind::Enum),
    "BorderStyleValues" => Some(ValueKind::Enum),
    "BorderValues" => Some(ValueKind::Enum),
    "BoxStyleValues" => Some(ValueKind::Enum),
    "BreakBinaryOperatorValues" => Some(ValueKind::Enum),
    "BreakBinarySubtractionValues" => Some(ValueKind::Enum),
    "BreakTextRestartLocationValues" => Some(ValueKind::Enum),
    "BreakValues" => Some(ValueKind::Enum),
    "BreakpointValues" => Some(ValueKind::Enum),
    "BroadcastTitle" => Some(ValueKind::String),
    "Broadcaster" => Some(ValueKind::String),
    "BuildNumberCreated" => Some(ValueKind::I32),
    "BuildNumberEdited" => Some(ValueKind::I32),
    "BuiltInUnitValues" => Some(ValueKind::Enum),
    "ByteValue" => Some(ValueKind::U8),
    "CachedView" => Some(ValueKind::String),
    "CalculateModeValues" => Some(ValueKind::Enum),
    "CalculatedMemberNumberFormat" => Some(ValueKind::Enum),
    "CalendarValues" => Some(ValueKind::Enum),
    "CalloutPlacementValues" => Some(ValueKind::Enum),
    "CameraObject" => Some(ValueKind::Enum),
    "CancelButton" => Some(ValueKind::Enum),
    "CaptionPositionValues" => Some(ValueKind::Enum),
    "CaseNumber" => Some(ValueKind::String),
    "Category" => Some(ValueKind::String),
    "CellCommentsValues" => Some(ValueKind::Enum),
    "CellFormulaValues" => Some(ValueKind::Enum),
    "CellValues" => Some(ValueKind::Enum),
    "CenterShapeMappingValues" => Some(ValueKind::Enum),
    "ChannelDataTypeValues" => Some(ValueKind::Enum),
    "ChannelValueOrientationValues" => Some(ValueKind::Enum),
    "ChapterNumber" => Some(ValueKind::String),
    "ChapterSeparatorValues" => Some(ValueKind::Enum),
    "CharacterSpacingValues" => Some(ValueKind::Enum),
    "Characters" => Some(ValueKind::I32),
    "CharactersWithSpaces" => Some(ValueKind::I32),
    "ChartBuildStepValues" => Some(ValueKind::Enum),
    "ChartSubElementValues" => Some(ValueKind::Enum),
    "Checked" => Some(ValueKind::I64),
    "CheckedValues" => Some(ValueKind::Enum),
    "ChildAlignmentValues" => Some(ValueKind::Enum),
    "ChildDirectionValues" => Some(ValueKind::Enum),
    "ChildOrderValues" => Some(ValueKind::Enum),
    "City" => Some(ValueKind::String),
    "ClassificationOutcomeType" => Some(ValueKind::Enum),
    "ClipboardFormat" => Some(ValueKind::Enum),
    "ClipboardFormatValues" => Some(ValueKind::Enum),
    "ColorApplicationMethodValues" => Some(ValueKind::Enum),
    "ColorModeValues" => Some(ValueKind::Enum),
    "ColorSchemeIndexValues" => Some(ValueKind::Enum),
    "ColorStyleMethodEnum" => Some(ValueKind::Enum),
    "Colored" => Some(ValueKind::Enum),
    "ColumnHidden" => Some(ValueKind::Enum),
    "ColumnId" => Some(ValueKind::I32),
    "ColumnOffset" => Some(ValueKind::Coordinate),
    "CombineBracketValues" => Some(ValueKind::Enum),
    "CommandValues" => Some(ValueKind::Enum),
    "CommentColumnTarget" => Some(ValueKind::I64),
    "CommentRowTarget" => Some(ValueKind::I64),
    "CommentStatus" => Some(ValueKind::Enum),
    "Comments" => Some(ValueKind::String),
    "CommentsValues" => Some(ValueKind::Enum),
    "Company" => Some(ValueKind::String),
    "CompanyAddress" => Some(ValueKind::String),
    "CompanyEmailAddress" => Some(ValueKind::String),
    "CompanyFaxNumber" => Some(ValueKind::String),
    "CompanyPhoneNumber" => Some(ValueKind::String),
    "CompatSettingNameValues" => Some(ValueKind::Enum),
    "CompoundLineValues" => Some(ValueKind::Enum),
    "ConditionalFormatValueObjectValues" => Some(ValueKind::Enum),
    "ConditionalFormatValues" => Some(ValueKind::Enum),
    "ConditionalFormattingOperatorValues" => Some(ValueKind::Enum),
    "ConditionalFormattingValueObjectTypeValues" => Some(ValueKind::Enum),
    "ConferenceName" => Some(ValueKind::String),
    "ConformanceClass" => Some(ValueKind::Enum),
    "ConformanceClassValues" => Some(ValueKind::Enum),
    "ConnectValues" => Some(ValueKind::Enum),
    "ConnectionValues" => Some(ValueKind::Enum),
    "ConnectorDimensionValues" => Some(ValueKind::Enum),
    "ConnectorPointValues" => Some(ValueKind::Enum),
    "ConnectorRoutingValues" => Some(ValueKind::Enum),
    "ConnectorValues" => Some(ValueKind::Enum),
    "ConstraintRelationshipValues" => Some(ValueKind::Enum),
    "ConstraintValues" => Some(ValueKind::Enum),
    "ContentStatus" => Some(ValueKind::String),
    "ContentType" => Some(ValueKind::String),
    "ContinueDirectionValues" => Some(ValueKind::Enum),
    "Coordinate32Value" => Some(ValueKind::Coordinate32),
    "CoordinateValue" => Some(ValueKind::Coordinate),
    "CopyrightXsdstring" => Some(ValueKind::String),
    "Corporate" => Some(ValueKind::String),
    "CountryRegion" => Some(ValueKind::String),
    "Court" => Some(ValueKind::String),
    "Created" => Some(ValueKind::String),
    "Creator" => Some(ValueKind::String),
    "CredentialsMethodValues" => Some(ValueKind::Enum),
    "CrossBetweenValues" => Some(ValueKind::Enum),
    "CrossesValues" => Some(ValueKind::Enum),
    "CryptAlgorithmClassValues" => Some(ValueKind::Enum),
    "CryptAlgorithmValues" => Some(ValueKind::Enum),
    "CryptProviderValues" => Some(ValueKind::Enum),
    "CustomMenusFile" => Some(ValueKind::String),
    "CustomToolbarsFile" => Some(ValueKind::String),
    "Data1" => Some(ValueKind::String),
    "Data2" => Some(ValueKind::String),
    "Data3" => Some(ValueKind::String),
    "DataBarAxisPositionValues" => Some(ValueKind::Enum),
    "DataBarDirectionValues" => Some(ValueKind::Enum),
    "DataConsolidateFunctionValues" => Some(ValueKind::Enum),
    "DataLabelPos" => Some(ValueKind::Enum),
    "DataLabelPositionValues" => Some(ValueKind::Enum),
    "DataLabelsPosition" => Some(ValueKind::Enum),
    "DataSourceValues" => Some(ValueKind::Enum),
    "DataValidationErrorStyleValues" => Some(ValueKind::Enum),
    "DataValidationImeModeValues" => Some(ValueKind::Enum),
    "DataValidationOperatorValues" => Some(ValueKind::Enum),
    "DataValidationValues" => Some(ValueKind::Enum),
    "DataViewAspectValues" => Some(ValueKind::Enum),
    "DateFormatValues" => Some(ValueKind::Enum),
    "DateTimeGroupingValues" => Some(ValueKind::Enum),
    "DateTimeValue" => Some(ValueKind::DateTime),
    "Day" => Some(ValueKind::String),
    "DayAccessed" => Some(ValueKind::String),
    "DdeObject" => Some(ValueKind::Enum),
    "DdeValues" => Some(ValueKind::Enum),
    "DecimalNumberOrPercentValue" => Some(ValueKind::DecimalNumberOrPercent),
    "DecimalValue" => Some(ValueKind::Decimal),
    "DefaultButton" => Some(ValueKind::Enum),
    "DefaultPropertyEditorNamespace" => Some(ValueKind::String),
    "DefaultSize" => Some(ValueKind::Enum),
    "Department" => Some(ValueKind::String),
    "Desc" => Some(ValueKind::String),
    "Description" => Some(ValueKind::String),
    "DetachConnection" => Some(ValueKind::Enum),
    "DiagramBuildStepValues" => Some(ValueKind::Enum),
    "DiagramBuildValues" => Some(ValueKind::Enum),
    "DirectionValues" => Some(ValueKind::Enum),
    "Disable3D" => Some(ValueKind::Enum),
    "Disable3DForListBoxAndDropDown" => Some(ValueKind::Enum),
    "Disabled" => Some(ValueKind::Enum),
    "DisjunctionTypeValues" => Some(ValueKind::Enum),
    "DismissButton" => Some(ValueKind::Enum),
    "DisplacedByCustomXmlValues" => Some(ValueKind::Enum),
    "DisplayBlanksAsValues" => Some(ValueKind::Enum),
    "DisplayLocation" => Some(ValueKind::Enum),
    "Distributor" => Some(ValueKind::String),
    "DocGridValues" => Some(ValueKind::Enum),
    "DocPartBehaviorValues" => Some(ValueKind::Enum),
    "DocPartGalleryValues" => Some(ValueKind::Enum),
    "DocPartValues" => Some(ValueKind::Enum),
    "DocumentAbstract" => Some(ValueKind::String),
    "DocumentConformance" => Some(ValueKind::Enum),
    "DocumentProtectionValues" => Some(ValueKind::Enum),
    "DocumentSecurity" => Some(ValueKind::I32),
    "DocumentTypeValues" => Some(ValueKind::Enum),
    "DoubleValue" => Some(ValueKind::F64),
    "DrawingmlAngleValue" => Some(ValueKind::I32),
    "DrawingmlPercentValue" => Some(ValueKind::I32),
    "DrawingmlPercentageValue" => Some(ValueKind::DrawingmlPercentage),
    "DropCapLocationValues" => Some(ValueKind::Enum),
    "DropLines" => Some(ValueKind::I64),
    "DropStyle" => Some(ValueKind::String),
    "DropStyleValues" => Some(ValueKind::Enum),
    "DynamicFilterValues" => Some(ValueKind::Enum),
    "DynamicGridEnabled" => Some(ValueKind::Enum),
    "EditAsValues" => Some(ValueKind::Enum),
    "EditValidationValues" => Some(ValueKind::Enum),
    "Edition" => Some(ValueKind::String),
    "EffectContainerValues" => Some(ValueKind::Enum),
    "ElementValues" => Some(ValueKind::Enum),
    "EmphasisMarkValues" => Some(ValueKind::Enum),
    "EmuValue" => Some(ValueKind::I64),
    "EndPointRoleValues" => Some(ValueKind::Enum),
    "EndnotePositionValues" => Some(ValueKind::Enum),
    "EntityType" => Some(ValueKind::Enum),
    "EntityTypeEnum" => Some(ValueKind::Enum),
    "ErrorBarDirectionValues" => Some(ValueKind::Enum),
    "ErrorBarValues" => Some(ValueKind::Enum),
    "ErrorValues" => Some(ValueKind::Enum),
    "EvenFooter" => Some(ValueKind::String),
    "EvenFooterXsdstring" => Some(ValueKind::String),
    "EvenHeader" => Some(ValueKind::String),
    "EvenHeaderXsdstring" => Some(ValueKind::String),
    "EventDocBuildingBlockAfterInsertXsdString" => Some(ValueKind::String),
    "EventDocCloseXsdString" => Some(ValueKind::String),
    "EventDocContentControlAfterInsertXsdString" => Some(ValueKind::String),
    "EventDocContentControlBeforeDeleteXsdString" => Some(ValueKind::String),
    "EventDocContentControlOnEnterXsdString" => Some(ValueKind::String),
    "EventDocContentControlOnExistXsdString" => Some(ValueKind::String),
    "EventDocContentControlUpdateXsdString" => Some(ValueKind::String),
    "EventDocNewXsdString" => Some(ValueKind::String),
    "EventDocOpenXsdString" => Some(ValueKind::String),
    "EventDocStoreUpdateXsdString" => Some(ValueKind::String),
    "EventDocSyncXsdString" => Some(ValueKind::String),
    "EventDocXmlAfterInsertXsdString" => Some(ValueKind::String),
    "EventDocXmlBeforeDeleteXsdString" => Some(ValueKind::String),
    "ExpandValues" => Some(ValueKind::Enum),
    "ExtFeatureType" => Some(ValueKind::Enum),
    "ExtSubFeatureType" => Some(ValueKind::Enum),
    "ExtendedBrushPropertyName" => Some(ValueKind::Enum),
    "ExtensionDropMode" => Some(ValueKind::Enum),
    "ExtensionHandlingBehaviorValues" => Some(ValueKind::Enum),
    "ExternalConnectionValues" => Some(ValueKind::Enum),
    "ExtrusionPlaneValues" => Some(ValueKind::Enum),
    "ExtrusionRenderValues" => Some(ValueKind::Enum),
    "ExtrusionValues" => Some(ValueKind::Enum),
    "FFormula" => Some(ValueKind::String),
    "FallbackDimensionValues" => Some(ValueKind::Enum),
    "FeatureType" => Some(ValueKind::Enum),
    "FieldCharValues" => Some(ValueKind::Enum),
    "FieldCodes" => Some(ValueKind::String),
    "FieldData" => Some(ValueKind::Base64Binary),
    "FieldSortValues" => Some(ValueKind::Enum),
    "FileTypeValues" => Some(ValueKind::Enum),
    "FillMethodValues" => Some(ValueKind::Enum),
    "FillType" => Some(ValueKind::Enum),
    "FillTypeExt" => Some(ValueKind::Enum),
    "FillTypeValues" => Some(ValueKind::Enum),
    "FillValues" => Some(ValueKind::Enum),
    "FilterOperatorValues" => Some(ValueKind::Enum),
    "First" => Some(ValueKind::String),
    "FirstButton" => Some(ValueKind::Enum),
    "FirstFooter" => Some(ValueKind::String),
    "FirstFooterXsdstring" => Some(ValueKind::String),
    "FirstHeader" => Some(ValueKind::String),
    "FirstHeaderXsdstring" => Some(ValueKind::String),
    "FixedPercentageValue" => Some(ValueKind::DrawingmlPercentage),
    "FlowDirectionValues" => Some(ValueKind::Enum),
    "FontCollectionIndexValues" => Some(ValueKind::Enum),
    "FontFamilyValues" => Some(ValueKind::Enum),
    "FontPitchValues" => Some(ValueKind::Enum),
    "FontSchemeValues" => Some(ValueKind::Enum),
    "FontTypeHintValues" => Some(ValueKind::Enum),
    "FooterCenter" => Some(ValueKind::String),
    "FooterLeft" => Some(ValueKind::String),
    "FooterRight" => Some(ValueKind::String),
    "FootnoteEndnoteValues" => Some(ValueKind::Enum),
    "FootnotePositionValues" => Some(ValueKind::Enum),
    "FormatActionValues" => Some(ValueKind::Enum),
    "FormatCode" => Some(ValueKind::String),
    "Formula" => Some(ValueKind::String),
    "FormulaDirection" => Some(ValueKind::Enum),
    "FormulaExpressionValues" => Some(ValueKind::Enum),
    "FormulaFormula" => Some(ValueKind::String),
    "FormulaGroup" => Some(ValueKind::String),
    "FormulaLink" => Some(ValueKind::String),
    "FormulaMacro" => Some(ValueKind::String),
    "FormulaPicture" => Some(ValueKind::String),
    "FormulaRange" => Some(ValueKind::String),
    "FormulaTextBox" => Some(ValueKind::String),
    "FractionTypeValues" => Some(ValueKind::Enum),
    "FrameLayoutValues" => Some(ValueKind::Enum),
    "FrameScrollbarVisibilityValues" => Some(ValueKind::Enum),
    "FunctionOperatorValues" => Some(ValueKind::Enum),
    "FunctionValues" => Some(ValueKind::Enum),
    "GalleryShowInRibbonValues" => Some(ValueKind::Enum),
    "GeoMappingLevel" => Some(ValueKind::Enum),
    "GeoProjectionType" => Some(ValueKind::Enum),
    "GlueSettings" => Some(ValueKind::I32),
    "GradientValues" => Some(ValueKind::Enum),
    "GroupByValues" => Some(ValueKind::Enum),
    "GroupingValues" => Some(ValueKind::Enum),
    "GrowDirectionValues" => Some(ValueKind::Enum),
    "GrowShrinkValues" => Some(ValueKind::Enum),
    "GuidString" => Some(ValueKind::String),
    "HeaderCenter" => Some(ValueKind::String),
    "HeaderFooterValues" => Some(ValueKind::Enum),
    "HeaderLeft" => Some(ValueKind::String),
    "HeaderRight" => Some(ValueKind::String),
    "HeightRuleValues" => Some(ValueKind::Enum),
    "HelpButton" => Some(ValueKind::Enum),
    "HexBinaryValue" => Some(ValueKind::HexBinary),
    "HiddenSlides" => Some(ValueKind::I32),
    "HierarchyAlignmentValues" => Some(ValueKind::Enum),
    "HierarchyBranchStyleValues" => Some(ValueKind::Enum),
    "HighlightColorValues" => Some(ValueKind::Enum),
    "HorizontalAlignment" => Some(ValueKind::Enum),
    "HorizontalAlignmentValues" => Some(ValueKind::Enum),
    "HorizontalAnchorValues" => Some(ValueKind::Enum),
    "HorizontalRelativePositionValues" => Some(ValueKind::Enum),
    "HorizontalRuleAlignmentValues" => Some(ValueKind::Enum),
    "HorizontalScrollBar" => Some(ValueKind::Enum),
    "HorizontalTextAlignment" => Some(ValueKind::String),
    "HpsMeasureValue" => Some(ValueKind::HpsMeasure),
    "HtmlFormattingValues" => Some(ValueKind::Enum),
    "HtmlPublishWebBrowserSupportValues" => Some(ValueKind::Enum),
    "HueDirectionValues" => Some(ValueKind::Enum),
    "HyperlinkBase" => Some(ValueKind::String),
    "HyperlinkColorEnum" => Some(ValueKind::Enum),
    "HyperlinksChanged" => Some(ValueKind::Enum),
    "HyphenationZoneValue" => Some(ValueKind::HyphenationZone),
    "Icon" => Some(ValueKind::Base64Binary),
    "IconSetTypeValues" => Some(ValueKind::Enum),
    "IconSetValues" => Some(ValueKind::Enum),
    "Id" => Some(ValueKind::String),
    "Identifier" => Some(ValueKind::String),
    "ImageAspectValues" => Some(ValueKind::Enum),
    "ImgDataImgData" => Some(ValueKind::Base64Binary),
    "Indefinite" => Some(ValueKind::Enum),
    "IndefiniteTimeDeclarationValues" => Some(ValueKind::Enum),
    "InfoTextValues" => Some(ValueKind::Enum),
    "InkEffectsType" => Some(ValueKind::Enum),
    "InputValidationType" => Some(ValueKind::I64),
    "InsetMarginValues" => Some(ValueKind::Enum),
    "Institution" => Some(ValueKind::String),
    "Int16Value" => Some(ValueKind::I16),
    "Int32Value" => Some(ValueKind::I32),
    "Int64Value" => Some(ValueKind::I64),
    "IntegerValue" => Some(ValueKind::I64),
    "InternetSiteTitle" => Some(ValueKind::String),
    "IntervalClosedSide" => Some(ValueKind::Enum),
    "Issue" => Some(ValueKind::String),
    "ItemSizeValues" => Some(ValueKind::Enum),
    "ItemValues" => Some(ValueKind::Enum),
    "IterateValues" => Some(ValueKind::Enum),
    "JournalName" => Some(ValueKind::String),
    "JustificationValues" => Some(ValueKind::Enum),
    "JustifyLastLine" => Some(ValueKind::Enum),
    "Key" => Some(ValueKind::String),
    "Keywords" => Some(ValueKind::String),
    "KnownContextNodeTypeValues" => Some(ValueKind::Enum),
    "KnownSemanticTypeValues" => Some(ValueKind::Enum),
    "LabelAlignmentValues" => Some(ValueKind::Enum),
    "Language" => Some(ValueKind::String),
    "Last" => Some(ValueKind::String),
    "LastEditFeatureXsdstring" => Some(ValueKind::String),
    "LastModifiedBy" => Some(ValueKind::String),
    "LastPrinted" => Some(ValueKind::String),
    "LastRefreshFeatureXsdstring" => Some(ValueKind::String),
    "LastUpdateFeatureXsdstring" => Some(ValueKind::String),
    "LayoutChildrenValues" => Some(ValueKind::Enum),
    "LayoutModeValues" => Some(ValueKind::Enum),
    "LayoutTargetValues" => Some(ValueKind::Enum),
    "LcId" => Some(ValueKind::String),
    "LegendPosition" => Some(ValueKind::Enum),
    "LegendPositionValues" => Some(ValueKind::Enum),
    "LevelJustificationValues" => Some(ValueKind::Enum),
    "LevelSuffixValues" => Some(ValueKind::Enum),
    "LigaturesValues" => Some(ValueKind::Enum),
    "LightRigDirectionValues" => Some(ValueKind::Enum),
    "LightRigTypeValues" => Some(ValueKind::Enum),
    "LightRigValues" => Some(ValueKind::Enum),
    "LimitLocationValues" => Some(ValueKind::Enum),
    "LineCapValues" => Some(ValueKind::Enum),
    "LineEndLengthValues" => Some(ValueKind::Enum),
    "LineEndValues" => Some(ValueKind::Enum),
    "LineEndWidthValues" => Some(ValueKind::Enum),
    "LineNumberRestartValues" => Some(ValueKind::Enum),
    "LineSketchSeed" => Some(ValueKind::U32),
    "LineSpacingRuleValues" => Some(ValueKind::Enum),
    "LineWidthScale" => Some(ValueKind::F64),
    "LinearDirectionValues" => Some(ValueKind::Enum),
    "Lines" => Some(ValueKind::I32),
    "LinkDirectionValues" => Some(ValueKind::Enum),
    "LinkType" => Some(ValueKind::Enum),
    "LinksUpToDate" => Some(ValueKind::Enum),
    "List" => Some(ValueKind::String),
    "ListBoxCallbackType" => Some(ValueKind::String),
    "ListItem" => Some(ValueKind::String),
    "Literal" => Some(ValueKind::String),
    "LockText" => Some(ValueKind::Enum),
    "Locked" => Some(ValueKind::Enum),
    "LockedField" => Some(ValueKind::Enum),
    "LockingValues" => Some(ValueKind::Enum),
    "MailMergeDataValues" => Some(ValueKind::Enum),
    "MailMergeDestinationValues" => Some(ValueKind::Enum),
    "MailMergeDocumentValues" => Some(ValueKind::Enum),
    "MailMergeOdsoFieldValues" => Some(ValueKind::Enum),
    "MailMergeSourceValues" => Some(ValueKind::Enum),
    "Manager" => Some(ValueKind::String),
    "MapOcxControl" => Some(ValueKind::Enum),
    "MappingTypeValues" => Some(ValueKind::Enum),
    "MarkerStyle" => Some(ValueKind::Enum),
    "MarkerStyleValues" => Some(ValueKind::Enum),
    "MdxFunctionValues" => Some(ValueKind::Enum),
    "MdxKpiPropertyValues" => Some(ValueKind::Enum),
    "MdxSetOrderValues" => Some(ValueKind::Enum),
    "MeasurementOrPercentValue" => Some(ValueKind::MeasurementOrPercent),
    "Medium" => Some(ValueKind::String),
    "MediumValues" => Some(ValueKind::Enum),
    "MergedCellValues" => Some(ValueKind::Enum),
    "Middle" => Some(ValueKind::String),
    "MinDropDownWidth" => Some(ValueKind::I64),
    "ModelTimeGroupingContentType" => Some(ValueKind::Enum),
    "Modified" => Some(ValueKind::String),
    "Month" => Some(ValueKind::String),
    "MonthAccessed" => Some(ValueKind::String),
    "MoveWithCells" => Some(ValueKind::Enum),
    "MovingPeriodStep" => Some(ValueKind::Enum),
    "MultiLevelValues" => Some(ValueKind::Enum),
    "MultiLine" => Some(ValueKind::Enum),
    "MultiSelections" => Some(ValueKind::String),
    "MultimediaClips" => Some(ValueKind::I32),
    "NextActionValues" => Some(ValueKind::Enum),
    "NodeHorizontalAlignmentValues" => Some(ValueKind::Enum),
    "NodeVerticalAlignmentValues" => Some(ValueKind::Enum),
    "Notes" => Some(ValueKind::I32),
    "NumberFormValues" => Some(ValueKind::Enum),
    "NumberFormatValues" => Some(ValueKind::Enum),
    "NumberSpacingValues" => Some(ValueKind::Enum),
    "NumberVolumes" => Some(ValueKind::String),
    "NumericDimensionType" => Some(ValueKind::Enum),
    "NumericValue" => Some(ValueKind::String),
    "OartAnchorType" => Some(ValueKind::Enum),
    "ObjectDisplayValues" => Some(ValueKind::Enum),
    "ObjectDrawAspect" => Some(ValueKind::Enum),
    "ObjectTypeValues" => Some(ValueKind::Enum),
    "ObjectUpdateMode" => Some(ValueKind::Enum),
    "ObjectValues" => Some(ValueKind::Enum),
    "OddFooter" => Some(ValueKind::String),
    "OddFooterXsdstring" => Some(ValueKind::String),
    "OddHeader" => Some(ValueKind::String),
    "OddHeaderXsdstring" => Some(ValueKind::String),
    "OfPieValues" => Some(ValueKind::Enum),
    "OffsetValues" => Some(ValueKind::Enum),
    "OlapSlicerCacheSortOrderValues" => Some(ValueKind::Enum),
    "OleChartBuildValues" => Some(ValueKind::Enum),
    "OleDrawAspectValues" => Some(ValueKind::Enum),
    "OleLinkValues" => Some(ValueKind::Enum),
    "OleObjectFollowColorSchemeValues" => Some(ValueKind::Enum),
    "OleUpdateModeValues" => Some(ValueKind::Enum),
    "OleUpdateValues" => Some(ValueKind::Enum),
    "OleValues" => Some(ValueKind::Enum),
    "OnOffOnlyValues" => Some(ValueKind::Enum),
    "OnOffValue" => Some(ValueKind::Enum),
    "OnOffValues" => Some(ValueKind::Enum),
    "OpenByDefault" => Some(ValueKind::String),
    "OpenXmlImgDataElement" => Some(ValueKind::Base64Binary),
    "Openxmlsdk49becffa3b034d138272D6ccb22579e3XsdunsignedInt" => Some(ValueKind::U32),
    "OrientationValues" => Some(ValueKind::Enum),
    "OrigImgDataImgData" => Some(ValueKind::Base64Binary),
    "OutputShapeValues" => Some(ValueKind::Enum),
    "PageBorderDisplayValues" => Some(ValueKind::Enum),
    "PageBorderOffsetValues" => Some(ValueKind::Enum),
    "PageBorderZOrderValues" => Some(ValueKind::Enum),
    "PageOrderValues" => Some(ValueKind::Enum),
    "PageOrientation" => Some(ValueKind::Enum),
    "PageOrientationValues" => Some(ValueKind::Enum),
    "PageSetupOrientationValues" => Some(ValueKind::Enum),
    "PaneStateValues" => Some(ValueKind::Enum),
    "PaneValues" => Some(ValueKind::Enum),
    "ParagraphBuildValues" => Some(ValueKind::Enum),
    "Paragraphs" => Some(ValueKind::I32),
    "ParameterIdValues" => Some(ValueKind::Enum),
    "ParameterValues" => Some(ValueKind::Enum),
    "ParentLabelLayoutVal" => Some(ValueKind::Enum),
    "PatentNumber" => Some(ValueKind::String),
    "PatentType" => Some(ValueKind::String),
    "PathFillModeValues" => Some(ValueKind::Enum),
    "PathShadeTypeValues" => Some(ValueKind::Enum),
    "PathShadeValues" => Some(ValueKind::Enum),
    "PatternValues" => Some(ValueKind::Enum),
    "PenAlignmentValues" => Some(ValueKind::Enum),
    "PenTipShapeValues" => Some(ValueKind::Enum),
    "PercentageHeight" => Some(ValueKind::DrawingmlPercentage),
    "PercentagePositionHeightOffset" => Some(ValueKind::DrawingmlPercentage),
    "PercentagePositionVerticalOffset" => Some(ValueKind::DrawingmlPercentage),
    "PercentageWidth" => Some(ValueKind::DrawingmlPercentage),
    "PeriodicalTitle" => Some(ValueKind::String),
    "PersistenceValues" => Some(ValueKind::Enum),
    "PhoneticAlignmentValues" => Some(ValueKind::Enum),
    "PhoneticValues" => Some(ValueKind::Enum),
    "PhotoAlbumFrameShapeValues" => Some(ValueKind::Enum),
    "PhotoAlbumLayoutValues" => Some(ValueKind::Enum),
    "PictureFormatValues" => Some(ValueKind::Enum),
    "PivotAreaValues" => Some(ValueKind::Enum),
    "PivotEditValueTypeValues" => Some(ValueKind::Enum),
    "PivotFilterValues" => Some(ValueKind::Enum),
    "PivotShowAsValues" => Some(ValueKind::Enum),
    "PivotTableAxisValues" => Some(ValueKind::Enum),
    "PivotTableName" => Some(ValueKind::String),
    "PlaceholderSizeValues" => Some(ValueKind::Enum),
    "PlaceholderValues" => Some(ValueKind::Enum),
    "PointValues" => Some(ValueKind::Enum),
    "PosAlign" => Some(ValueKind::Enum),
    "PositionOffset" => Some(ValueKind::I32),
    "PositiveCoordinate32Value" => Some(ValueKind::Coordinate32),
    "PositiveCoordinateValue" => Some(ValueKind::Coordinate),
    "PositiveDrawingmlPercentageValue" => Some(ValueKind::DrawingmlPercentage),
    "PositiveFixedPercentageValue" => Some(ValueKind::DrawingmlPercentage),
    "PositiveUniversalMeasureValue" => Some(ValueKind::UniversalMeasure),
    "PresentationFormat" => Some(ValueKind::String),
    "PresetCameraTypeValues" => Some(ValueKind::Enum),
    "PresetCameraValues" => Some(ValueKind::Enum),
    "PresetColorValues" => Some(ValueKind::Enum),
    "PresetLineDashValues" => Some(ValueKind::Enum),
    "PresetMaterialTypeValues" => Some(ValueKind::Enum),
    "PresetPatternValues" => Some(ValueKind::Enum),
    "PresetShadowValues" => Some(ValueKind::Enum),
    "PresetZoomValues" => Some(ValueKind::Enum),
    "PreviousActionValues" => Some(ValueKind::Enum),
    "PrintColorModeValues" => Some(ValueKind::Enum),
    "PrintErrorValues" => Some(ValueKind::Enum),
    "PrintObject" => Some(ValueKind::Enum),
    "PrintOutputValues" => Some(ValueKind::Enum),
    "ProductionCompany" => Some(ValueKind::String),
    "ProofingErrorValues" => Some(ValueKind::Enum),
    "ProofingStateValues" => Some(ValueKind::Enum),
    "PropertyEditorNamespace" => Some(ValueKind::String),
    "ProtectBkgnds" => Some(ValueKind::Enum),
    "ProtectMasters" => Some(ValueKind::Enum),
    "ProtectShapes" => Some(ValueKind::Enum),
    "ProtectStyles" => Some(ValueKind::Enum),
    "PublicationTitle" => Some(ValueKind::String),
    "PublishDate" => Some(ValueKind::String),
    "Publisher" => Some(ValueKind::String),
    "PyramidAccentPositionValues" => Some(ValueKind::Enum),
    "PyramidAccentTextMarginValues" => Some(ValueKind::Enum),
    "QualifierValues" => Some(ValueKind::Enum),
    "QuartileMethod" => Some(ValueKind::Enum),
    "QuestionFormat" => Some(ValueKind::Enum),
    "QuestionType" => Some(ValueKind::Enum),
    "RadarStyleValues" => Some(ValueKind::Enum),
    "RangePermissionEditingGroupValues" => Some(ValueKind::Enum),
    "RasterOperationValues" => Some(ValueKind::Enum),
    "RecalculateAlways" => Some(ValueKind::Enum),
    "RecordingNumber" => Some(ValueKind::String),
    "RectangleAlignmentValues" => Some(ValueKind::Enum),
    "ReferenceModeValues" => Some(ValueKind::Enum),
    "ReferenceOrder" => Some(ValueKind::String),
    "ReferenceSequence" => Some(ValueKind::String),
    "RegionLabelLayoutEnum" => Some(ValueKind::Enum),
    "RelXsdstring" => Some(ValueKind::String),
    "RelationValues" => Some(ValueKind::Enum),
    "Reporter" => Some(ValueKind::String),
    "RequiredFeatureXsdstring" => Some(ValueKind::String),
    "ResetXsdboolean" => Some(ValueKind::Enum),
    "ResizeHandlesStringValues" => Some(ValueKind::Enum),
    "ResizeWithCells" => Some(ValueKind::Enum),
    "ResourceLinkage" => Some(ValueKind::Enum),
    "RestartNumberValues" => Some(ValueKind::Enum),
    "Revision" => Some(ValueKind::String),
    "RevisionActionValues" => Some(ValueKind::Enum),
    "RevisionContext" => Some(ValueKind::Enum),
    "RichFormatPropertyType" => Some(ValueKind::Enum),
    "RichValueFallbackType" => Some(ValueKind::Enum),
    "RichValueValueType" => Some(ValueKind::Enum),
    "RotationPathValues" => Some(ValueKind::Enum),
    "RowColVisualOp" => Some(ValueKind::Enum),
    "RowColumnActionValues" => Some(ValueKind::Enum),
    "RowHidden" => Some(ValueKind::Enum),
    "RowId" => Some(ValueKind::I32),
    "RowOffset" => Some(ValueKind::Coordinate),
    "RubyAlignValues" => Some(ValueKind::Enum),
    "RuleFilter" => Some(ValueKind::String),
    "RuleTest" => Some(ValueKind::String),
    "RuleValues" => Some(ValueKind::Enum),
    "RwColAction" => Some(ValueKind::Enum),
    "SByteValue" => Some(ValueKind::I8),
    "STorageType" => Some(ValueKind::Enum),
    "SXsdstring" => Some(ValueKind::String),
    "ScaleCrop" => Some(ValueKind::Enum),
    "ScatterStyleValues" => Some(ValueKind::Enum),
    "SchemeColorValues" => Some(ValueKind::Enum),
    "Scope" => Some(ValueKind::String),
    "ScopeValues" => Some(ValueKind::Enum),
    "ScreenSizeValues" => Some(ValueKind::Enum),
    "ScriptExtended" => Some(ValueKind::String),
    "ScriptLanguage" => Some(ValueKind::I64),
    "ScriptLocation" => Some(ValueKind::I64),
    "ScriptText" => Some(ValueKind::String),
    "ScriptValues" => Some(ValueKind::Enum),
    "ScrollBarIncrement" => Some(ValueKind::I64),
    "ScrollBarMax" => Some(ValueKind::I64),
    "ScrollBarMin" => Some(ValueKind::I64),
    "ScrollBarPageIncrement" => Some(ValueKind::I64),
    "ScrollBarPosition" => Some(ValueKind::I64),
    "ScrollBarWidth" => Some(ValueKind::I64),
    "SdtAppearance" => Some(ValueKind::Enum),
    "SecondaryChildAlignmentValues" => Some(ValueKind::Enum),
    "SecondaryLinearDirectionValues" => Some(ValueKind::Enum),
    "SecretEdit" => Some(ValueKind::Enum),
    "SectionMarkValues" => Some(ValueKind::Enum),
    "SelectionEntry" => Some(ValueKind::I64),
    "SelectionType" => Some(ValueKind::String),
    "SelectionTypeValues" => Some(ValueKind::Enum),
    "Separator" => Some(ValueKind::String),
    "SeparatorXsdstring" => Some(ValueKind::String),
    "SequenceOfReferences" => Some(ValueKind::String),
    "SeriesLayout" => Some(ValueKind::Enum),
    "ShadingPatternValues" => Some(ValueKind::Enum),
    "ShadowValues" => Some(ValueKind::Enum),
    "ShapeDelimiterValues" => Some(ValueKind::Enum),
    "ShapeTypeValues" => Some(ValueKind::Enum),
    "ShapeValues" => Some(ValueKind::Enum),
    "SharedDocument" => Some(ValueKind::Enum),
    "SheetOp" => Some(ValueKind::Enum),
    "SheetStateValues" => Some(ValueKind::Enum),
    "SheetViewValues" => Some(ValueKind::Enum),
    "ShortTitle" => Some(ValueKind::String),
    "ShowConnectionPoints" => Some(ValueKind::Enum),
    "ShowDataAsValues" => Some(ValueKind::Enum),
    "ShowGrid" => Some(ValueKind::Enum),
    "ShowGuides" => Some(ValueKind::Enum),
    "ShowOnOpen" => Some(ValueKind::Enum),
    "ShowPageBreaks" => Some(ValueKind::Enum),
    "ShowRulers" => Some(ValueKind::Enum),
    "SidePos" => Some(ValueKind::Enum),
    "SignedHpsMeasureValue" => Some(ValueKind::SignedHpsMeasure),
    "SignedTwipsMeasureValue" => Some(ValueKind::SignedTwipsMeasure),
    "SingleValue" => Some(ValueKind::F32),
    "SizeRelativeHorizontallyValues" => Some(ValueKind::Enum),
    "SizeRelativeVerticallyValues" => Some(ValueKind::Enum),
    "SizeRepresentsValues" => Some(ValueKind::Enum),
    "SizeValues" => Some(ValueKind::Enum),
    "SlicerCacheCrossFilterValues" => Some(ValueKind::Enum),
    "SlicerStyleTypeValues" => Some(ValueKind::Enum),
    "SlideLayoutValues" => Some(ValueKind::Enum),
    "SlideSizeValues" => Some(ValueKind::Enum),
    "Slides" => Some(ValueKind::I32),
    "SnapAngle" => Some(ValueKind::F64),
    "SnapExtensions" => Some(ValueKind::I32),
    "SnapSettings" => Some(ValueKind::I32),
    "SndDataImgData" => Some(ValueKind::Base64Binary),
    "SortByValues" => Some(ValueKind::Enum),
    "SortMethodValues" => Some(ValueKind::Enum),
    "SortValues" => Some(ValueKind::Enum),
    "SourceType" => Some(ValueKind::Enum),
    "SourceValues" => Some(ValueKind::Enum),
    "SpaceProcessingModeValues" => Some(ValueKind::Enum),
    "SparklineAxisMinMaxValues" => Some(ValueKind::Enum),
    "SparklineTypeValues" => Some(ValueKind::Enum),
    "SplitValues" => Some(ValueKind::Enum),
    "SplitterBarStateValues" => Some(ValueKind::Enum),
    "StandardAngleUnitsValues" => Some(ValueKind::Enum),
    "StandardBrushPropertyNameValues" => Some(ValueKind::Enum),
    "StandardChannelNameValues" => Some(ValueKind::Enum),
    "StandardChannelPropertyNameValues" => Some(ValueKind::Enum),
    "StandardLengthUnitsValues" => Some(ValueKind::Enum),
    "StandardMassForceUnitsValues" => Some(ValueKind::Enum),
    "StandardNumber" => Some(ValueKind::String),
    "StandardOtherUnitsValues" => Some(ValueKind::Enum),
    "StandardPerAngleUnitsValues" => Some(ValueKind::Enum),
    "StandardPerLengthUnitsValues" => Some(ValueKind::Enum),
    "StandardPerMassForceUnitsValues" => Some(ValueKind::Enum),
    "StandardPerOtherUnitsValues" => Some(ValueKind::Enum),
    "StandardPerTimeUnitsValues" => Some(ValueKind::Enum),
    "StandardTimeUnitsValues" => Some(ValueKind::Enum),
    "StartingElementValues" => Some(ValueKind::Enum),
    "StateProvince" => Some(ValueKind::String),
    "Station" => Some(ValueKind::String),
    "StencilGroup" => Some(ValueKind::I32),
    "StencilGroupPos" => Some(ValueKind::I32),
    "StrictCharacterSet" => Some(ValueKind::Enum),
    "String" => Some(ValueKind::String),
    "StringDimensionType" => Some(ValueKind::Enum),
    "StringValue" => Some(ValueKind::String),
    "StrokeArrowLengthValues" => Some(ValueKind::Enum),
    "StrokeArrowValues" => Some(ValueKind::Enum),
    "StrokeArrowWidthValues" => Some(ValueKind::Enum),
    "StrokeEndCapValues" => Some(ValueKind::Enum),
    "StrokeFillTypeValues" => Some(ValueKind::Enum),
    "StrokeJoinStyleValues" => Some(ValueKind::Enum),
    "StrokeLineStyleValues" => Some(ValueKind::Enum),
    "Style2Values" => Some(ValueKind::Enum),
    "StyleColorEnum" => Some(ValueKind::Enum),
    "StyleEntryModifierEnum" => Some(ValueKind::Enum),
    "StylePaneSortMethodsValues" => Some(ValueKind::Enum),
    "StyleReferenceModifierEnum" => Some(ValueKind::Enum),
    "StyleValues" => Some(ValueKind::Enum),
    "SubFeatureType" => Some(ValueKind::Enum),
    "Subject" => Some(ValueKind::String),
    "SupportingPropertyBagArrayValueType" => Some(ValueKind::Enum),
    "SupportingPropertyBagValue" => Some(ValueKind::String),
    "SupportingPropertyBagValueType" => Some(ValueKind::Enum),
    "SurveyPosition" => Some(ValueKind::Enum),
    "SxvCellType" => Some(ValueKind::Enum),
    "SyncedQuestionId" => Some(ValueKind::String),
    "SystemColorValues" => Some(ValueKind::Enum),
    "TabSplitterPos" => Some(ValueKind::F64),
    "TabStopLeaderCharValues" => Some(ValueKind::Enum),
    "TabStopValues" => Some(ValueKind::Enum),
    "TableApplyValues" => Some(ValueKind::Enum),
    "TableInterpolationValues" => Some(ValueKind::Enum),
    "TableLayoutValues" => Some(ValueKind::Enum),
    "TableOverlapValues" => Some(ValueKind::Enum),
    "TableRowAlignmentValues" => Some(ValueKind::Enum),
    "TableStyleId" => Some(ValueKind::String),
    "TableStyleOverrideValues" => Some(ValueKind::Enum),
    "TableStyleValues" => Some(ValueKind::Enum),
    "TableValues" => Some(ValueKind::Enum),
    "TableVerticalAlignmentValues" => Some(ValueKind::Enum),
    "TableWidthUnitValues" => Some(ValueKind::Enum),
    "TableWidthValues" => Some(ValueKind::Enum),
    "TabularSlicerCacheSortOrderValues" => Some(ValueKind::Enum),
    "Tag" => Some(ValueKind::String),
    "TargetMode" => Some(ValueKind::Enum),
    "TargetScreenSize" => Some(ValueKind::Enum),
    "TargetScreenSizeValues" => Some(ValueKind::Enum),
    "TaskSizesValues" => Some(ValueKind::Enum),
    "Template" => Some(ValueKind::String),
    "Text" => Some(ValueKind::String),
    "TextAlignmentTypeValues" => Some(ValueKind::Enum),
    "TextAlignmentValues" => Some(ValueKind::Enum),
    "TextAnchorHorizontalValues" => Some(ValueKind::Enum),
    "TextAnchorVerticalValues" => Some(ValueKind::Enum),
    "TextAnchoringTypeValues" => Some(ValueKind::Enum),
    "TextAutoNumberSchemeValues" => Some(ValueKind::Enum),
    "TextBlockDirectionValues" => Some(ValueKind::Enum),
    "TextBoxFormFieldValues" => Some(ValueKind::Enum),
    "TextBoxTightWrapValues" => Some(ValueKind::Enum),
    "TextBulletSizeDecimalValue" => Some(ValueKind::I32),
    "TextBulletSizePercentValue" => Some(ValueKind::I32),
    "TextBulletSizeValue" => Some(ValueKind::TextBulletSize),
    "TextCapsValues" => Some(ValueKind::Enum),
    "TextDirectionValues" => Some(ValueKind::Enum),
    "TextEffectValues" => Some(ValueKind::Enum),
    "TextFieldGuid" => Some(ValueKind::String),
    "TextFontAlignmentValues" => Some(ValueKind::Enum),
    "TextFontScalePercentOrPercentStringValue" => Some(ValueKind::DrawingmlPercentage),
    "TextFontSizeValue" => Some(ValueKind::I32),
    "TextHorizontalAlignmentValues" => Some(ValueKind::Enum),
    "TextHorizontalOverflowValues" => Some(ValueKind::Enum),
    "TextPointValue" => Some(ValueKind::TextPoint),
    "TextShapeValues" => Some(ValueKind::Enum),
    "TextSpacingPercentOrPercentStringValue" => Some(ValueKind::DrawingmlPercentage),
    "TextSpacingPointValue" => Some(ValueKind::I32),
    "TextStrikeValues" => Some(ValueKind::Enum),
    "TextTabAlignmentValues" => Some(ValueKind::Enum),
    "TextUnderlineValues" => Some(ValueKind::Enum),
    "TextVerticalAlignmentValues" => Some(ValueKind::Enum),
    "TextVerticalOverflowValues" => Some(ValueKind::Enum),
    "TextVerticalValues" => Some(ValueKind::Enum),
    "TextWrappingValues" => Some(ValueKind::Enum),
    "Theater" => Some(ValueKind::String),
    "ThemeColorValues" => Some(ValueKind::Enum),
    "ThemeFontValues" => Some(ValueKind::Enum),
    "ThesisType" => Some(ValueKind::String),
    "TickLabelPositionNinch" => Some(ValueKind::Enum),
    "TickLabelPositionValues" => Some(ValueKind::Enum),
    "TickMarkNinch" => Some(ValueKind::Enum),
    "TickMarkValues" => Some(ValueKind::Enum),
    "TickMarksType" => Some(ValueKind::Enum),
    "TileFlipValues" => Some(ValueKind::Enum),
    "TimeCreated" => Some(ValueKind::DateTime),
    "TimeEdited" => Some(ValueKind::DateTime),
    "TimeNodeFillValues" => Some(ValueKind::Enum),
    "TimeNodeMasterRelationValues" => Some(ValueKind::Enum),
    "TimeNodePresetClassValues" => Some(ValueKind::Enum),
    "TimeNodeRestartValues" => Some(ValueKind::Enum),
    "TimeNodeSyncValues" => Some(ValueKind::Enum),
    "TimeNodeValues" => Some(ValueKind::Enum),
    "TimePeriodValues" => Some(ValueKind::Enum),
    "TimePrinted" => Some(ValueKind::DateTime),
    "TimeSaved" => Some(ValueKind::DateTime),
    "TimeUnitValues" => Some(ValueKind::Enum),
    "TimelineStyleType" => Some(ValueKind::Enum),
    "Title" => Some(ValueKind::String),
    "TitlePosition" => Some(ValueKind::Enum),
    "TotalTime" => Some(ValueKind::I32),
    "TotalsRowFunctionValues" => Some(ValueKind::Enum),
    "TraceContinuationValues" => Some(ValueKind::Enum),
    "TraceTypeValues" => Some(ValueKind::Enum),
    "TransitionCenterDirectionTypeValues" => Some(ValueKind::Enum),
    "TransitionCornerDirectionValues" => Some(ValueKind::Enum),
    "TransitionInOutDirectionValues" => Some(ValueKind::Enum),
    "TransitionLeftRightDirectionTypeValues" => Some(ValueKind::Enum),
    "TransitionPatternValues" => Some(ValueKind::Enum),
    "TransitionShredPatternValues" => Some(ValueKind::Enum),
    "TransitionSlideDirectionValues" => Some(ValueKind::Enum),
    "TransitionSpeedValues" => Some(ValueKind::Enum),
    "TrendlineName" => Some(ValueKind::String),
    "TrendlineValues" => Some(ValueKind::Enum),
    "TriggerEventValues" => Some(ValueKind::Enum),
    "TriggerRuntimeNodeValues" => Some(ValueKind::Enum),
    "TrueFalseBlankValue" => Some(ValueKind::Enum),
    "TrueFalseValue" => Some(ValueKind::Enum),
    "TrueOnlyValues" => Some(ValueKind::Enum),
    "TwipsMeasureValue" => Some(ValueKind::TwipsMeasure),
    "TwipsValue" => Some(ValueKind::I64),
    "UInt16Value" => Some(ValueKind::U16),
    "UInt32Value" => Some(ValueKind::U32),
    "UInt64Value" => Some(ValueKind::U64),
    "UiObject" => Some(ValueKind::Enum),
    "UnderlineValues" => Some(ValueKind::Enum),
    "UniversalMeasureValue" => Some(ValueKind::UniversalMeasure),
    "UnsignedDecimalValue" => Some(ValueKind::U64),
    "UpdateLinksBehaviorValues" => Some(ValueKind::Enum),
    "UrlString" => Some(ValueKind::String),
    "UseBoundsXsdboolean" => Some(ValueKind::Enum),
    "VXsdstring" => Some(ValueKind::String),
    "ValidIds" => Some(ValueKind::Enum),
    "Value" => Some(ValueKind::String),
    "VariableValues" => Some(ValueKind::Enum),
    "VectorBaseValues" => Some(ValueKind::Enum),
    "Version" => Some(ValueKind::String),
    "VerticalAlignment" => Some(ValueKind::Enum),
    "VerticalAlignmentRunValues" => Some(ValueKind::Enum),
    "VerticalAlignmentValues" => Some(ValueKind::Enum),
    "VerticalAnchorValues" => Some(ValueKind::Enum),
    "VerticalJustificationValues" => Some(ValueKind::Enum),
    "VerticalMergeRevisionValues" => Some(ValueKind::Enum),
    "VerticalPositionValues" => Some(ValueKind::Enum),
    "VerticalRelativePositionValues" => Some(ValueKind::Enum),
    "VerticalScrollBar" => Some(ValueKind::Enum),
    "VerticalTextAlignment" => Some(ValueKind::String),
    "VerticalTextAlignmentValues" => Some(ValueKind::Enum),
    "ViewValues" => Some(ValueKind::Enum),
    "VisibilityValues" => Some(ValueKind::Enum),
    "Visible" => Some(ValueKind::Enum),
    "VmlFixedValue" => Some(ValueKind::I32),
    "VolatileDependencyValues" => Some(ValueKind::Enum),
    "VolatileValues" => Some(ValueKind::Enum),
    "Volume" => Some(ValueKind::String),
    "VtBlob" => Some(ValueKind::Base64Binary),
    "VtBool" => Some(ValueKind::Enum),
    "VtByte" => Some(ValueKind::I8),
    "VtClassId" => Some(ValueKind::String),
    "VtCurrency" => Some(ValueKind::String),
    "VtDate" => Some(ValueKind::DateTime),
    "VtDecimal" => Some(ValueKind::Decimal),
    "VtDouble" => Some(ValueKind::F64),
    "VtError" => Some(ValueKind::String),
    "VtFileTime" => Some(ValueKind::DateTime),
    "VtFloat" => Some(ValueKind::F32),
    "VtInt32" => Some(ValueKind::I32),
    "VtInt64" => Some(ValueKind::I64),
    "VtInteger" => Some(ValueKind::I32),
    "VtShort" => Some(ValueKind::I16),
    "VtStorage" => Some(ValueKind::Base64Binary),
    "VtStreamData" => Some(ValueKind::Base64Binary),
    "VtUnsignedByte" => Some(ValueKind::U8),
    "VtUnsignedInt32" => Some(ValueKind::U32),
    "VtUnsignedInt64" => Some(ValueKind::U64),
    "VtUnsignedInteger" => Some(ValueKind::U32),
    "VtUnsignedShort" => Some(ValueKind::U16),
    "VtbString" => Some(ValueKind::String),
    "Vtlpstr" => Some(ValueKind::String),
    "Vtlpwstr" => Some(ValueKind::String),
    "VtoBlob" => Some(ValueKind::Base64Binary),
    "VtoStorage" => Some(ValueKind::Base64Binary),
    "VtoStreamData" => Some(ValueKind::Base64Binary),
    "WebColorValues" => Some(ValueKind::Enum),
    "WebScreenSizeValues" => Some(ValueKind::Enum),
    "WebSourceValues" => Some(ValueKind::Enum),
    "WordPercentValue" => Some(ValueKind::I64),
    "Words" => Some(ValueKind::I32),
    "WrapSideValues" => Some(ValueKind::Enum),
    "WrapTextValues" => Some(ValueKind::Enum),
    "WrapValues" => Some(ValueKind::Enum),
    "XPosition" => Some(ValueKind::F64),
    "XmlDataValues" => Some(ValueKind::Enum),
    "Xsdbase64Binary" => Some(ValueKind::Base64Binary),
    "Xsdboolean" => Some(ValueKind::Enum),
    "Xsddouble" => Some(ValueKind::F64),
    "Xsdinteger" => Some(ValueKind::I64),
    "XsdunsignedInt" => Some(ValueKind::U32),
    "XsiTypeValue" => Some(ValueKind::Enum),
    "XsnFileLocation" => Some(ValueKind::String),
    "XsnLocation" => Some(ValueKind::String),
    "Xstring" => Some(ValueKind::String),
    "YPosition" => Some(ValueKind::F64),
    "Year" => Some(ValueKind::String),
    "YearAccessed" => Some(ValueKind::String),
    "f32" => Some(ValueKind::F32),
    "f64" => Some(ValueKind::F64),
    "i16" => Some(ValueKind::I16),
    "i32" => Some(ValueKind::I32),
    "i64" => Some(ValueKind::I64),
    "i8" => Some(ValueKind::I8),
    "str" => Some(ValueKind::String),
    "u16" => Some(ValueKind::U16),
    "u32" => Some(ValueKind::U32),
    "u64" => Some(ValueKind::U64),
    "u8" => Some(ValueKind::U8),
    _ => None,
  }
}
fn kind_by_type_and_qname(name: &str, qname: &str) -> Option<ValueKind> {
  match (name, qname) {
    ("Pages", "ap:Pages") => Some(ValueKind::I32),
    ("Pages", "b:Pages") => Some(ValueKind::String),
    _ => None,
  }
}
fn kind_by_qname(qname: &str) -> Option<ValueKind> {
  match qname {
    "a:tableStyleId" => Some(ValueKind::String),
    "b:AbbreviatedCaseNumber" => Some(ValueKind::String),
    "b:AlbumTitle" => Some(ValueKind::String),
    "b:BookTitle" => Some(ValueKind::String),
    "b:BroadcastTitle" => Some(ValueKind::String),
    "b:Broadcaster" => Some(ValueKind::String),
    "b:CaseNumber" => Some(ValueKind::String),
    "b:ChapterNumber" => Some(ValueKind::String),
    "b:City" => Some(ValueKind::String),
    "b:Comments" => Some(ValueKind::String),
    "b:ConferenceName" => Some(ValueKind::String),
    "b:Corporate" => Some(ValueKind::String),
    "b:CountryRegion" => Some(ValueKind::String),
    "b:Court" => Some(ValueKind::String),
    "b:Day" => Some(ValueKind::String),
    "b:DayAccessed" => Some(ValueKind::String),
    "b:Department" => Some(ValueKind::String),
    "b:Distributor" => Some(ValueKind::String),
    "b:Edition" => Some(ValueKind::String),
    "b:Guid" => Some(ValueKind::String),
    "b:Institution" => Some(ValueKind::String),
    "b:InternetSiteTitle" => Some(ValueKind::String),
    "b:Issue" => Some(ValueKind::String),
    "b:JournalName" => Some(ValueKind::String),
    "b:LCID" => Some(ValueKind::String),
    "b:Medium" => Some(ValueKind::String),
    "b:Month" => Some(ValueKind::String),
    "b:MonthAccessed" => Some(ValueKind::String),
    "b:NumberVolumes" => Some(ValueKind::String),
    "b:Pages" => Some(ValueKind::String),
    "b:PatentNumber" => Some(ValueKind::String),
    "b:PeriodicalTitle" => Some(ValueKind::String),
    "b:ProductionCompany" => Some(ValueKind::String),
    "b:PublicationTitle" => Some(ValueKind::String),
    "b:Publisher" => Some(ValueKind::String),
    "b:RecordingNumber" => Some(ValueKind::String),
    "b:RefOrder" => Some(ValueKind::String),
    "b:Reporter" => Some(ValueKind::String),
    "b:ShortTitle" => Some(ValueKind::String),
    "b:SourceType" => Some(ValueKind::Enum),
    "b:StandardNumber" => Some(ValueKind::String),
    "b:StateProvince" => Some(ValueKind::String),
    "b:Station" => Some(ValueKind::String),
    "b:Tag" => Some(ValueKind::String),
    "b:Theater" => Some(ValueKind::String),
    "b:ThesisType" => Some(ValueKind::String),
    "b:Title" => Some(ValueKind::String),
    "b:Type" => Some(ValueKind::String),
    "b:URL" => Some(ValueKind::String),
    "b:Version" => Some(ValueKind::String),
    "b:Volume" => Some(ValueKind::String),
    "b:Year" => Some(ValueKind::String),
    "b:YearAccessed" => Some(ValueKind::String),
    "c:v" => Some(ValueKind::String),
    "cdr:x" => Some(ValueKind::F64),
    "cdr:y" => Some(ValueKind::F64),
    "cs:lineWidthScale" => Some(ValueKind::F64),
    "cx:binary" => Some(ValueKind::Base64Binary),
    "cx:v" => Some(ValueKind::String),
    "emma:literal" => Some(ValueKind::String),
    "oac:imgData" => Some(ValueKind::Base64Binary),
    "oac:origImgData" => Some(ValueKind::Base64Binary),
    "visio:AlternateNames" => Some(ValueKind::String),
    "visio:AttachedToolbars" => Some(ValueKind::Base64Binary),
    "visio:BuildNumberCreated" => Some(ValueKind::I32),
    "visio:BuildNumberEdited" => Some(ValueKind::I32),
    "visio:Category" => Some(ValueKind::String),
    "visio:Company" => Some(ValueKind::String),
    "visio:Creator" => Some(ValueKind::String),
    "visio:CustomMenusFile" => Some(ValueKind::String),
    "visio:CustomToolbarsFile" => Some(ValueKind::String),
    "visio:Data1" => Some(ValueKind::String),
    "visio:Data2" => Some(ValueKind::String),
    "visio:Data3" => Some(ValueKind::String),
    "visio:Desc" => Some(ValueKind::String),
    "visio:DynamicGridEnabled" => Some(ValueKind::Enum),
    "visio:FooterCenter" => Some(ValueKind::String),
    "visio:FooterLeft" => Some(ValueKind::String),
    "visio:FooterRight" => Some(ValueKind::String),
    "visio:GlueSettings" => Some(ValueKind::I32),
    "visio:HeaderCenter" => Some(ValueKind::String),
    "visio:HeaderLeft" => Some(ValueKind::String),
    "visio:HeaderRight" => Some(ValueKind::String),
    "visio:Icon" => Some(ValueKind::Base64Binary),
    "visio:Keywords" => Some(ValueKind::String),
    "visio:Manager" => Some(ValueKind::String),
    "visio:ProtectBkgnds" => Some(ValueKind::Enum),
    "visio:ProtectMasters" => Some(ValueKind::Enum),
    "visio:ProtectShapes" => Some(ValueKind::Enum),
    "visio:ProtectStyles" => Some(ValueKind::Enum),
    "visio:SnapExtensions" => Some(ValueKind::I32),
    "visio:SnapSettings" => Some(ValueKind::I32),
    "visio:Subject" => Some(ValueKind::String),
    "visio:Template" => Some(ValueKind::String),
    "visio:TimeCreated" => Some(ValueKind::DateTime),
    "visio:TimeEdited" => Some(ValueKind::DateTime),
    "visio:TimePrinted" => Some(ValueKind::DateTime),
    "visio:TimeSaved" => Some(ValueKind::DateTime),
    "visio:Title" => Some(ValueKind::String),
    "vt:blob" => Some(ValueKind::Base64Binary),
    "vt:bool" => Some(ValueKind::Enum),
    "vt:bstr" => Some(ValueKind::String),
    "vt:clsid" => Some(ValueKind::String),
    "vt:cy" => Some(ValueKind::String),
    "vt:date" => Some(ValueKind::DateTime),
    "vt:decimal" => Some(ValueKind::Decimal),
    "vt:error" => Some(ValueKind::String),
    "vt:filetime" => Some(ValueKind::DateTime),
    "vt:i1" => Some(ValueKind::I8),
    "vt:i2" => Some(ValueKind::I16),
    "vt:i4" => Some(ValueKind::I32),
    "vt:i8" => Some(ValueKind::I64),
    "vt:int" => Some(ValueKind::I32),
    "vt:lpstr" => Some(ValueKind::String),
    "vt:lpwstr" => Some(ValueKind::String),
    "vt:oblob" => Some(ValueKind::Base64Binary),
    "vt:ostorage" => Some(ValueKind::Base64Binary),
    "vt:ostream" => Some(ValueKind::Base64Binary),
    "vt:r4" => Some(ValueKind::F32),
    "vt:r8" => Some(ValueKind::F64),
    "vt:storage" => Some(ValueKind::Base64Binary),
    "vt:stream" => Some(ValueKind::Base64Binary),
    "vt:ui1" => Some(ValueKind::U8),
    "vt:ui2" => Some(ValueKind::U16),
    "vt:ui4" => Some(ValueKind::U32),
    "vt:ui8" => Some(ValueKind::U64),
    "vt:uint" => Some(ValueKind::U32),
    "wp14:pctPosHOffset" => Some(ValueKind::DrawingmlPercentage),
    "wp14:pctPosVOffset" => Some(ValueKind::DrawingmlPercentage),
    "wp:align" => Some(ValueKind::Enum),
    "wp:posOffset" => Some(ValueKind::I32),
    "x14:id" => Some(ValueKind::String),
    "xdr:col" => Some(ValueKind::I32),
    "xdr:colOff" => Some(ValueKind::Coordinate),
    "xdr:row" => Some(ValueKind::I32),
    "xdr:rowOff" => Some(ValueKind::Coordinate),
    "xfpb:b" => Some(ValueKind::Enum),
    "xfpb:bagId" => Some(ValueKind::U32),
    "xfpb:d" => Some(ValueKind::F64),
    "xfpb:i" => Some(ValueKind::I64),
    "xfpb:rel" => Some(ValueKind::String),
    "xfpb:s" => Some(ValueKind::String),
    "xlpar:autoRefresh" => Some(ValueKind::Enum),
    "xne:f" => Some(ValueKind::String),
    "xvml:Accel" => Some(ValueKind::U8),
    "xvml:Accel2" => Some(ValueKind::U8),
    "xvml:Anchor" => Some(ValueKind::String),
    "xvml:AutoFill" => Some(ValueKind::Enum),
    "xvml:AutoLine" => Some(ValueKind::Enum),
    "xvml:AutoPict" => Some(ValueKind::Enum),
    "xvml:AutoScale" => Some(ValueKind::Enum),
    "xvml:CF" => Some(ValueKind::Enum),
    "xvml:Camera" => Some(ValueKind::Enum),
    "xvml:Cancel" => Some(ValueKind::Enum),
    "xvml:Checked" => Some(ValueKind::I64),
    "xvml:ColHidden" => Some(ValueKind::Enum),
    "xvml:Colored" => Some(ValueKind::Enum),
    "xvml:Column" => Some(ValueKind::I64),
    "xvml:DDE" => Some(ValueKind::Enum),
    "xvml:Default" => Some(ValueKind::Enum),
    "xvml:DefaultSize" => Some(ValueKind::Enum),
    "xvml:Disabled" => Some(ValueKind::Enum),
    "xvml:Dismiss" => Some(ValueKind::Enum),
    "xvml:DropLines" => Some(ValueKind::I64),
    "xvml:DropStyle" => Some(ValueKind::String),
    "xvml:Dx" => Some(ValueKind::I64),
    "xvml:FirstButton" => Some(ValueKind::Enum),
    "xvml:FmlaGroup" => Some(ValueKind::String),
    "xvml:FmlaLink" => Some(ValueKind::String),
    "xvml:FmlaMacro" => Some(ValueKind::String),
    "xvml:FmlaPict" => Some(ValueKind::String),
    "xvml:FmlaRange" => Some(ValueKind::String),
    "xvml:FmlaTxbx" => Some(ValueKind::String),
    "xvml:Help" => Some(ValueKind::Enum),
    "xvml:Horiz" => Some(ValueKind::Enum),
    "xvml:Inc" => Some(ValueKind::I64),
    "xvml:JustLastX" => Some(ValueKind::Enum),
    "xvml:LCT" => Some(ValueKind::String),
    "xvml:ListItem" => Some(ValueKind::String),
    "xvml:LockText" => Some(ValueKind::Enum),
    "xvml:Locked" => Some(ValueKind::Enum),
    "xvml:MapOCX" => Some(ValueKind::Enum),
    "xvml:Max" => Some(ValueKind::I64),
    "xvml:Min" => Some(ValueKind::I64),
    "xvml:MoveWithCells" => Some(ValueKind::Enum),
    "xvml:MultiLine" => Some(ValueKind::Enum),
    "xvml:MultiSel" => Some(ValueKind::String),
    "xvml:NoThreeD" => Some(ValueKind::Enum),
    "xvml:NoThreeD2" => Some(ValueKind::Enum),
    "xvml:Page" => Some(ValueKind::I64),
    "xvml:PrintObject" => Some(ValueKind::Enum),
    "xvml:RecalcAlways" => Some(ValueKind::Enum),
    "xvml:Row" => Some(ValueKind::I64),
    "xvml:RowHidden" => Some(ValueKind::Enum),
    "xvml:ScriptExtended" => Some(ValueKind::String),
    "xvml:ScriptLanguage" => Some(ValueKind::I64),
    "xvml:ScriptLocation" => Some(ValueKind::I64),
    "xvml:ScriptText" => Some(ValueKind::String),
    "xvml:SecretEdit" => Some(ValueKind::Enum),
    "xvml:Sel" => Some(ValueKind::I64),
    "xvml:SelType" => Some(ValueKind::String),
    "xvml:SizeWithCells" => Some(ValueKind::Enum),
    "xvml:TextHAlign" => Some(ValueKind::String),
    "xvml:TextVAlign" => Some(ValueKind::String),
    "xvml:UIObj" => Some(ValueKind::Enum),
    "xvml:VScroll" => Some(ValueKind::Enum),
    "xvml:VTEdit" => Some(ValueKind::I64),
    "xvml:Val" => Some(ValueKind::I64),
    "xvml:ValidIds" => Some(ValueKind::Enum),
    "xvml:Visible" => Some(ValueKind::Enum),
    "xvml:WidthMin" => Some(ValueKind::I64),
    "xxpim:implicitMeasureSupport" => Some(ValueKind::Enum),
    _ => None,
  }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableHint {
  None,
  Row(&'static str),
  Cell(&'static str, Option<(&'static str, &'static str)>),
  Text,
}
pub(crate) fn table_hint(qname: &str, ident: &syn::Ident) -> TableHint {
  match qname {
    "" if ident == "XstringType" => TableHint::Text,
    "visio:Cell" if ident == "Cell" => TableHint::Cell("V", None),
    "x:c" if ident == "Cell" => TableHint::Cell("r", Some(("x:v", "XstringType"))),
    "x:cell" if ident == "ExternalCell" => TableHint::Cell("r", Some(("x:v", "XstringType"))),
    "x:row" if ident == "ExternalRow" => TableHint::Row("x:cell"),
    "x:row" if ident == "Row" => TableHint::Row("x:c"),
    _ => TableHint::None,
  }
}
pub(crate) fn attribute_reader(qname: &str, ident: &syn::Ident) -> Option<&'static str> {
  match (qname, ident.to_string().as_str()) {
    ("xxl21:absoluteUrl", "AbsoluteUrlAlternateUrl")
    | ("xxl21:relativeUrl", "RelativeUrlAlternateUrl") => Some("AbsoluteUrlAlternateUrl"),
    ("m:begChr", "BeginChar")
    | ("m:chr", "AccentChar")
    | ("m:endChr", "EndChar")
    | ("m:mathFont", "MathFont")
    | ("m:sepChr", "SeparatorChar") => Some("AccentChar"),
    ("xlrdwi:address", "AddressWebImageSupportingRichDataRelationship")
    | ("xlrdwi:blip", "BlipWebImageSupportingRichDataRelationship")
    | ("xlrdwi:moreImagesAddress", "MoreImagesAddressWebImageSupportingRichDataRelationship") => {
      Some("AddressWebImageSupportingRichDataRelationship")
    }
    ("wne:acd", "AllocatedCommandKeyboardCustomization")
    | ("wne:acdEntry", "AllocatedCommandManifestEntry") => {
      Some("AllocatedCommandKeyboardCustomization")
    }
    ("a:alphaBiLevel", "AlphaBiLevel") | ("a:biLevel", "BiLevel") => Some("AlphaBiLevel"),
    ("a:alphaMod", "AlphaModulation") | ("a:hueMod", "HueModulation") => Some("AlphaModulation"),
    ("a14:artisticChalkSketch", "ArtisticChalkSketch")
    | ("a14:artisticCrisscrossEtching", "ArtisticCrisscrossEtching")
    | ("a14:artisticMosiaicBubbles", "ArtisticMosaicBubbles")
    | ("a14:artisticPencilSketch", "ArtisticPencilSketch") => Some("ArtisticChalkSketch"),
    ("a14:artisticGlass", "ArtisticGlass") | ("a14:artisticTexturizer", "ArtisticTexturizer") => {
      Some("ArtisticGlass")
    }
    ("a14:artisticGlowDiffused", "ArtisticGlowDiffused")
    | ("a14:artisticPaintStrokes", "ArtisticPaintStrokes") => Some("ArtisticGlowDiffused"),
    ("a14:artisticGlowEdges", "ArtisticGlowEdges")
    | ("a14:artisticPlasticWrap", "ArtisticPlasticWrap") => Some("ArtisticGlowEdges"),
    ("a14:artisticPaintBrush", "ArtisticPaintBrush")
    | ("a14:artisticWatercolorSponge", "ArtisticWatercolorSponge") => Some("ArtisticPaintBrush"),
    ("p1912:asgn", "AsgnTaskAssignUnassignUser")
    | ("p1912:atrbtn", "AtrbtnTaskAssignUnassignUser")
    | ("p1912:unAsgn", "UnAsgnTaskAssignUnassignUser")
    | ("p216:asgn", "AsgnTaskAssignUnassignUser")
    | ("p216:atrbtn", "AtrbtnTaskAssignUnassignUser")
    | ("p216:unAsgn", "UnAsgnTaskAssignUnassignUser")
    | ("p228:asgn", "AsgnTaskAssignUnassignUser")
    | ("p228:atrbtn", "AtrbtnTaskAssignUnassignUser") => Some("AtrbtnTaskAssignUnassignUser"),
    ("t:Assign", "AssignTaskUser")
    | ("t:Attribution", "AttributionTaskUser")
    | ("t:Unassign", "UnassignTaskUser") => Some("AttributionTaskUser"),
    ("c:axId", "AxisId")
    | ("c:crossAx", "CrossingAxis")
    | ("c:tickLblSkip", "TickLabelSkip")
    | ("c:tickMarkSkip", "TickMarkSkip") => Some("AxisId"),
    ("c:baseTimeUnit", "BaseTimeUnit")
    | ("c:majorTimeUnit", "MajorTimeUnit")
    | ("c:minorTimeUnit", "MinorTimeUnit") => Some("BaseTimeUnit"),
    ("a:bevel", "Bevel")
    | ("a:bevelB", "BevelBottom")
    | ("a:bevelT", "BevelTop")
    | ("w14:bevelB", "BevelBottom")
    | ("w14:bevelT", "BevelTop") => Some("BevelTop"),
    ("p:blinds", "BlindsTransition")
    | ("p:checker", "CheckerTransition")
    | ("p:comb", "CombTransition")
    | ("p:randomBar", "RandomBarTransition") => Some("BlindsTransition"),
    ("x:b", "Bold")
    | ("x:condense", "Condense")
    | ("x:extend", "Extend")
    | ("x:i", "Italic")
    | ("x:outline", "Outline")
    | ("x:shadow", "Shadow")
    | ("x:strike", "Strike") => Some("Bold"),
    ("w:bookmarkEnd", "BookmarkEnd")
    | ("w:commentRangeEnd", "CommentRangeEnd")
    | ("w:commentRangeStart", "CommentRangeStart")
    | ("w:moveFromRangeEnd", "MoveFromRangeEnd")
    | ("w:moveToRangeEnd", "MoveToRangeEnd") => Some("BookmarkEnd"),
    ("w:bar", "BarBorder")
    | ("w:bdr", "Border")
    | ("w:between", "BetweenBorder")
    | ("w:bottom", "BottomBorder")
    | ("w:end", "EndBorder")
    | ("w:insideH", "InsideHorizontalBorder")
    | ("w:insideV", "InsideVerticalBorder")
    | ("w:left", "LeftBorder")
    | ("w:right", "RightBorder")
    | ("w:start", "StartBorder")
    | ("w:tl2br", "TopLeftToBottomRightCellBorder")
    | ("w:top", "TopBorder")
    | ("w:tr2bl", "TopRightToBottomLeftCellBorder") => Some("Border"),
    ("a:buFont", "BulletFont")
    | ("a:cs", "ComplexScriptFont")
    | ("a:ea", "EastAsianFont")
    | ("a:latin", "LatinFont")
    | ("a:sym", "SymbolFont") => Some("BulletFont"),
    ("p:by", "ByPosition")
    | ("p:from", "FromPosition")
    | ("p:rCtr", "RotationCenter")
    | ("p:to", "ToPosition") => Some("ByPosition"),
    ("cs:categoryAxis", "CategoryAxisProperties")
    | ("cs:seriesAxis", "SeriesAxisProperties")
    | ("cs:valueAxis", "ValueAxisProperties") => Some("CategoryAxisProperties"),
    ("w:cellDel", "CellDeletion")
    | ("w:cellIns", "CellInsertion")
    | ("w:customXmlDelRangeStart", "CustomXmlDelRangeStart")
    | ("w:customXmlInsRangeStart", "CustomXmlInsRangeStart")
    | ("w:customXmlMoveFromRangeStart", "CustomXmlMoveFromRangeStart")
    | ("w:customXmlMoveToRangeStart", "CustomXmlMoveToRangeStart")
    | ("w:del", "Deleted")
    | ("w:ins", "Inserted")
    | ("w:moveFrom", "MoveFrom")
    | ("w:moveTo", "MoveTo") => Some("CellInsertion"),
    ("w15:chartTrackingRefBased", "ChartTrackingRefBased")
    | ("w15:collapsed", "DefaultCollapsed")
    | ("w15:doNotAllowInsertDeleteSection", "DoNotAllowInsertDeleteSection")
    | ("w15:webExtensionCreated", "WebExtensionCreated")
    | ("w15:webExtensionLinked", "WebExtensionLinked") => Some("ChartTrackingRefBased"),
    ("w14:checkedState", "CheckedState") | ("w14:uncheckedState", "UncheckedState") => {
      Some("CheckedState")
    }
    ("x:bgColor", "BackgroundColor")
    | ("x:color", "Color")
    | ("x:fgColor", "ForegroundColor")
    | ("x:tabColor", "TabColor") => Some("Color"),
    ("dgm:desc", "ColorTransformDescription")
    | ("dgm:desc", "Description")
    | ("dgm:desc", "StyleLabelDescription")
    | ("dgm:title", "ColorDefinitionTitle")
    | ("dgm:title", "StyleDefinitionTitle")
    | ("dgm:title", "Title") => Some("ColorDefinitionTitle"),
    ("dgm:cat", "Category")
    | ("dgm:cat", "ColorTransformCategory")
    | ("dgm:cat", "StyleDisplayCategory") => Some("ColorTransformCategory"),
    ("m:cSp", "ColumnSpacing")
    | ("m:interSp", "InterSpacing")
    | ("m:intraSp", "IntraSpacing")
    | ("m:lMargin", "LeftMargin")
    | ("m:postSp", "PostSpacing")
    | ("m:preSp", "PreSpacing")
    | ("m:rMargin", "RightMargin")
    | ("m:wrapIndent", "WrapIndent") => Some("ColumnSpacing"),
    ("p1912:comment", "CommentAnchor")
    | ("p1912:undo", "TaskUndo")
    | ("p216:comment", "CommentAnchor")
    | ("p216:undo", "TaskUndo")
    | ("p228:comment", "CommentAnchor")
    | ("p228:undo", "TaskUndo") => Some("CommentAnchor"),
    ("pc2:cmMK", "CommentV2Moniker") | ("pc2:cmRplyMk", "CommentReplyV2Moniker") => {
      Some("CommentV2Moniker")
    }
    ("w14:conflictDel", "ConflictDeletion")
    | ("w14:conflictIns", "ConflictInsertion")
    | ("w14:customXmlConflictDelRangeStart", "CustomXmlConflictDeletionRangeStart")
    | ("w14:customXmlConflictInsRangeStart", "CustomXmlConflictInsertionRangeStart") => {
      Some("ConflictInsertion")
    }
    ("w14:checked", "Checked")
    | ("w14:cntxtAlts", "ContextualAlternatives")
    | ("w14:conflictMode", "ConflictMode")
    | ("w14:discardImageEditingData", "DiscardImageEditingData") => Some("ContextualAlternatives"),
    ("p:cover", "CoverTransition") | ("p:pull", "PullTransition") => Some("CoverTransition"),
    ("visio:cp", "Cp") | ("visio:pp", "Pp") | ("visio:tp", "Tp") => Some("Cp"),
    ("c:backward", "Backward")
    | ("c:crossesAt", "CrossesAt")
    | ("c:custUnit", "CustomDisplayUnit")
    | ("c:forward", "Forward")
    | ("c:h", "Height")
    | ("c:intercept", "Intercept")
    | ("c:logBase", "LogBase")
    | ("c:majorUnit", "MajorUnit")
    | ("c:max", "MaxAxisValue")
    | ("c:min", "MinAxisValue")
    | ("c:minorUnit", "MinorUnit")
    | ("c:pictureStackUnit", "PictureStackUnit")
    | ("c:splitPos", "SplitPosition")
    | ("c:val", "ErrorBarValue")
    | ("c:w", "Width")
    | ("c:x", "Left")
    | ("c:y", "Top") => Some("CrossesAt"),
    ("w14:customXmlConflictDelRangeEnd", "CustomXmlConflictDeletionRangeEnd")
    | ("w14:customXmlConflictInsRangeEnd", "CustomXmlConflictInsertionRangeEnd") => {
      Some("CustomXmlConflictInsertionRangeEnd")
    }
    ("w:commentReference", "CommentReference")
    | ("w:customXmlDelRangeEnd", "CustomXmlDelRangeEnd")
    | ("w:customXmlInsRangeEnd", "CustomXmlInsRangeEnd")
    | ("w:customXmlMoveFromRangeEnd", "CustomXmlMoveFromRangeEnd")
    | ("w:customXmlMoveToRangeEnd", "CustomXmlMoveToRangeEnd") => Some("CustomXmlInsRangeEnd"),
    ("p:bold", "BoldFont")
    | ("p:boldItalic", "BoldItalicFont")
    | ("p:custData", "CustomerData")
    | ("p:italic", "ItalicFont")
    | ("p:regular", "RegularFont")
    | ("p:tags", "CustomerDataTags") => Some("CustomerData"),
    ("p:cut", "CutTransition") | ("p:fade", "FadeTransition") => Some("CutTransition"),
    ("cx:dataId", "DataId") | ("cx:idx", "UnsignedIntegerType") => Some("DataId"),
    ("x:dataRef", "DataReference") | ("x:worksheetSource", "WorksheetSource") => {
      Some("DataReference")
    }
    ("p14:doors", "DoorsTransition") | ("p14:window", "WindowTransition") => {
      Some("DoorsTransition")
    }
    ("c14:dropZoneCategories", "DropZoneCategories")
    | ("c14:dropZoneData", "DropZoneData")
    | ("c14:dropZoneFilter", "DropZoneFilter")
    | ("c14:dropZoneSeries", "DropZoneSeries")
    | ("c14:dropZonesVisible", "DropZonesVisible")
    | ("c14:inSketchMode", "InSketchMode")
    | ("c14:showSketchBtn", "ShowSketchButton") => Some("DropZoneFilter"),
    ("w:embedBold", "EmbedBoldFont")
    | ("w:embedBoldItalic", "EmbedBoldItalicFont")
    | ("w:embedItalic", "EmbedItalicFont")
    | ("w:embedRegular", "EmbedRegularFont") => Some("EmbedRegularFont"),
    ("c15:autoCat", "AutoGeneneratedCategories")
    | ("c15:bubble3D", "Bubble3D")
    | ("c15:invertIfNegative", "InvertIfNegativeBoolean")
    | ("c15:showDataLabelsRange", "ShowDataLabelsRange")
    | ("c15:showLeaderLines", "ShowLeaderLines")
    | ("c15:xForSave", "ExceptionForSave") => Some("ExceptionForSave"),
    ("a:chExt", "ChildExtents") | ("a:ext", "Extents") => Some("Extents"),
    ("x:field", "Field") | ("x:fieldUsage", "FieldUsage") => Some("FieldUsage"),
    ("oac:fillRect", "FillRectRelativeRectProps") | ("oac:srcRect", "SrcRectRelativeRectProps") => {
      Some("FillRectRelativeRectProps")
    }
    ("a:fillToRect", "FillToRectangle") | ("a:tileRect", "TileRectangle") => {
      Some("FillToRectangle")
    }
    ("x:charset", "FontCharSet")
    | ("x:charset", "RunPropertyCharSet")
    | ("x:family", "FontFamily")
    | ("x:family", "FontFamilyNumbering") => Some("FontFamily"),
    ("w:hps", "PhoneticGuideTextFontSize")
    | ("w:hpsBaseText", "PhoneticGuideBaseTextSize")
    | ("w:size", "FormFieldSize")
    | ("w:sz", "FontSize")
    | ("w:szCs", "FontSizeComplexScript") => Some("FontSize"),
    ("w:endnoteReference", "EndnoteReference") | ("w:footnoteReference", "FootnoteReference") => {
      Some("FootnoteReference")
    }
    ("w:endnote", "EndnoteSpecialReference") | ("w:footnote", "FootnoteSpecialReference") => {
      Some("FootnoteSpecialReference")
    }
    ("a14:backgroundMark", "BackgroundMark") | ("a14:foregroundMark", "ForegroundMark") => {
      Some("ForegroundMark")
    }
    ("w:guid", "DocPartId") | ("w:name", "FormFieldName") => Some("FormFieldName"),
    ("cx:geoDataEntityQuery", "GeoDataEntityQuery")
    | ("cx:geoDataPointToEntityQuery", "GeoDataPointToEntityQuery") => Some("GeoDataEntityQuery"),
    ("cx:geoParentEntitiesQuery", "GeoParentEntitiesQuery")
    | ("cx:geoParentEntity", "GeoParentEntity") => Some("GeoParentEntitiesQuery"),
    ("p:gridSpacing", "GridSpacing") | ("p:notesSz", "NotesSize") => Some("GridSpacing"),
    ("a:headEnd", "HeadEnd") | ("a:tailEnd", "TailEnd") => Some("HeadEnd"),
    ("c:depthPercent", "DepthPercent")
    | ("c:firstSliceAng", "FirstSliceAngle")
    | ("c:gapDepth", "GapDepth")
    | ("c:gapWidth", "GapWidth")
    | ("c:hPercent", "HeightPercent")
    | ("c:lblOffset", "LabelOffset")
    | ("c:rotY", "RotateY")
    | ("c:secondPieSize", "SecondPieSize") => Some("HeightPercent"),
    ("w:helpText", "HelpText") | ("w:statusText", "StatusText") => Some("HelpText"),
    ("w:hMerge", "HorizontalMerge") | ("w:vMerge", "VerticalMerge") => Some("HorizontalMerge"),
    ("x14:cfIcon", "ConditionalFormattingIcon") | ("x14:iconFilter", "IconFilter") => {
      Some("IconFilter")
    }
    ("c:explosion", "Explosion")
    | ("c:fmtId", "FormatId")
    | ("c:idx", "Index")
    | ("c:order", "Order")
    | ("c:period", "Period")
    | ("c:ptCount", "PointCount")
    | ("c:secondPiePt", "SecondPiePoint") => Some("Index"),
    ("p:inkTgt", "InkTarget") | ("p:subSp", "SubShape") => Some("InkTarget"),
    ("c16:bubble3D", "Bubble3DBoolean")
    | ("c16:invertIfNegative", "InvertIfNegativeBoolean")
    | ("c16:showExpandCollapseFieldButtons", "BooleanFalse") => Some("InvertIfNegativeBoolean"),
    ("mso14:item", "ItemBackstageItem") | ("mso14:radioButton", "RadioButtonBackstageItem") => {
      Some("ItemBackstageItem")
    }
    ("m:defJc", "DefaultJustification") | ("m:jc", "Justification") => Some("Justification"),
    ("w:active", "Active")
    | ("w:adjustLineHeightInTable", "AdjustLineHeightInTable")
    | ("w:adjustRightInd", "AdjustRightIndent")
    | ("w:alignBordersAndEdges", "AlignBorderAndEdges")
    | ("w:alignTablesRowByRow", "AlignTablesRowByRow")
    | ("w:allowPNG", "AllowPng")
    | ("w:allowSpaceOfSameStyleInTable", "AllowSpaceOfSameStyleInTable")
    | ("w:alwaysMergeEmptyNamespace", "AlwaysMergeEmptyNamespace")
    | ("w:alwaysShowPlaceholderText", "AlwaysShowPlaceholderText")
    | ("w:applyBreakingRules", "ApplyBreakingRules")
    | ("w:autoFormatOverride", "AutoFormatOverride")
    | ("w:autoHyphenation", "AutoHyphenation")
    | ("w:autoRedefine", "AutoRedefine")
    | ("w:autoSpaceDE", "AutoSpaceDe")
    | ("w:autoSpaceDN", "AutoSpaceDn")
    | ("w:autoSpaceLikeWord95", "AutoSpaceLikeWord95")
    | ("w:autofitToFirstFixedWidthCell", "AutofitToFirstFixedWidthCell")
    | ("w:b", "Bold")
    | ("w:bCs", "BoldComplexScript")
    | ("w:balanceSingleByteDoubleByteWidth", "BalanceSingleByteDoubleByteWidth")
    | ("w:bidi", "BiDi")
    | ("w:bidiVisual", "BiDiVisual")
    | ("w:blockQuote", "BlockQuote")
    | ("w:bodyDiv", "BodyDiv")
    | ("w:bookFoldPrinting", "BookFoldPrinting")
    | ("w:bookFoldRevPrinting", "BookFoldReversePrinting")
    | ("w:bordersDoNotSurroundFooter", "BordersDoNotSurroundFooter")
    | ("w:bordersDoNotSurroundHeader", "BordersDoNotSurroundHeader")
    | ("w:cachedColBalance", "CachedColumnBalance")
    | ("w:calcOnExit", "CalculateOnExit")
    | ("w:cantSplit", "CantSplit")
    | ("w:caps", "Caps")
    | ("w:checked", "Checked")
    | ("w:contextualSpacing", "ContextualSpacing")
    | ("w:convMailMergeEsc", "ConvertMailMergeEscape")
    | ("w:cs", "ComplexScript")
    | ("w:default", "DefaultCheckBoxFormFieldState")
    | ("w:dirty", "Dirty")
    | ("w:displayBackgroundShape", "DisplayBackgroundShape")
    | ("w:displayHangulFixedWidth", "DisplayHangulFixedWidth")
    | ("w:doNotAutoCompressPictures", "DoNotAutoCompressPictures")
    | ("w:doNotAutofitConstrainedTables", "DoNotAutofitConstrainedTables")
    | ("w:doNotBreakConstrainedForcedTable", "DoNotBreakConstrainedForcedTable")
    | ("w:doNotBreakWrappedTables", "DoNotBreakWrappedTables")
    | ("w:doNotDemarcateInvalidXml", "DoNotDemarcateInvalidXml")
    | ("w:doNotDisplayPageBoundaries", "DoNotDisplayPageBoundaries")
    | ("w:doNotEmbedSmartTags", "DoNotEmbedSmartTags")
    | ("w:doNotExpandShiftReturn", "DoNotExpandShiftReturn")
    | ("w:doNotHyphenateCaps", "DoNotHyphenateCaps")
    | ("w:doNotIncludeSubdocsInStats", "DoNotIncludeSubdocsInStats")
    | ("w:doNotLeaveBackslashAlone", "DoNotLeaveBackslashAlone")
    | ("w:doNotOrganizeInFolder", "DoNotOrganizeInFolder")
    | ("w:doNotRelyOnCSS", "DoNotRelyOnCss")
    | ("w:doNotSaveAsSingleFile", "DoNotSaveAsSingleFile")
    | ("w:doNotShadeFormData", "DoNotShadeFormData")
    | ("w:doNotSnapToGridInCell", "DoNotSnapToGridInCell")
    | ("w:doNotSuppressBlankLines", "DoNotSuppressBlankLines")
    | ("w:doNotSuppressIndentation", "DoNotSuppressIndentation")
    | ("w:doNotSuppressParagraphBorders", "DoNotSuppressParagraphBorders")
    | ("w:doNotTrackFormatting", "DoNotTrackFormatting")
    | ("w:doNotTrackMoves", "DoNotTrackMoves")
    | ("w:doNotUseEastAsianBreakRules", "DoNotUseEastAsianBreakRules")
    | ("w:doNotUseHTMLParagraphAutoSpacing", "DoNotUseHtmlParagraphAutoSpacing")
    | ("w:doNotUseIndentAsNumberingTabStop", "DoNotUseIndentAsNumberingTabStop")
    | ("w:doNotUseLongFileNames", "DoNotUseLongFileNames")
    | ("w:doNotUseMarginsForDrawingGridOrigin", "DoNotUseMarginsForDrawingGridOrigin")
    | ("w:doNotValidateAgainstSchema", "DoNotValidateAgainstSchema")
    | ("w:doNotVertAlignCellWithSp", "DoNotVerticallyAlignCellWithShape")
    | ("w:doNotVertAlignInTxbx", "DoNotVerticallyAlignInTextBox")
    | ("w:doNotWrapTextWithPunct", "DoNotWrapTextWithPunctuation")
    | ("w:docPartUnique", "DocPartUnique")
    | ("w:dstrike", "DoubleStrike")
    | ("w:dynamicAddress", "DynamicAddress")
    | ("w:embedSystemFonts", "EmbedSystemFonts")
    | ("w:embedTrueTypeFonts", "EmbedTrueTypeFonts")
    | ("w:emboss", "Emboss")
    | ("w:enabled", "Enabled")
    | ("w:evenAndOddHeaders", "EvenAndOddHeaders")
    | ("w:fHdr", "FirstRowHeader")
    | ("w:flatBorders", "FlatBorders")
    | ("w:footnoteLayoutLikeWW8", "FootnoteLayoutLikeWord8")
    | ("w:forgetLastTabAlignment", "ForgetLastTabAlignment")
    | ("w:formProt", "FormProtection")
    | ("w:formsDesign", "FormsDesign")
    | ("w:growAutofit", "GrowAutofit")
    | ("w:gutterAtTop", "GutterAtTop")
    | ("w:hidden", "Hidden")
    | ("w:hideGrammaticalErrors", "HideGrammaticalErrors")
    | ("w:hideMark", "HideMark")
    | ("w:hideSpellingErrors", "HideSpellingErrors")
    | ("w:i", "Italic")
    | ("w:iCs", "ItalicComplexScript")
    | ("w:ignoreMixedContent", "IgnoreMixedContent")
    | ("w:imprint", "Imprint")
    | ("w:isLgl", "IsLegalNumberingStyle")
    | ("w:keepLines", "KeepLines")
    | ("w:keepNext", "KeepNext")
    | ("w:kinsoku", "Kinsoku")
    | ("w:layoutRawTableWidth", "LayoutRawTableWidth")
    | ("w:layoutTableRowsApart", "LayoutTableRowsApart")
    | ("w:lineWrapLikeWord6", "LineWrapLikeWord6")
    | ("w:linkStyles", "LinkStyles")
    | ("w:linkToQuery", "LinkToQuery")
    | ("w:linkedToFile", "LinkedToFile")
    | ("w:locked", "Locked")
    | ("w:mailAsAttachment", "MailAsAttachment")
    | ("w:matchSrc", "MatchSource")
    | ("w:mirrorIndents", "MirrorIndents")
    | ("w:mirrorMargins", "MirrorMargins")
    | ("w:mwSmallCaps", "MacWordSmallCaps")
    | ("w:noBorder", "NoBorder")
    | ("w:noColumnBalance", "NoColumnBalance")
    | ("w:noEndnote", "NoEndnote")
    | ("w:noExtraLineSpacing", "NoExtraLineSpacing")
    | ("w:noLeading", "NoLeading")
    | ("w:noProof", "NoProof")
    | ("w:noPunctuationKerning", "NoPunctuationKerning")
    | ("w:noResizeAllowed", "NoResizeAllowed")
    | ("w:noSpaceRaiseLower", "NoSpaceRaiseLower")
    | ("w:noTabHangInd", "NoTabHangIndent")
    | ("w:noWrap", "NoWrap")
    | ("w:notTrueType", "NotTrueType")
    | ("w:oMath", "OfficeMath")
    | ("w:optimizeForBrowser", "OptimizeForBrowser")
    | ("w:outline", "Outline")
    | ("w:overflowPunct", "OverflowPunctuation")
    | ("w:pageBreakBefore", "PageBreakBefore")
    | ("w:personal", "Personal")
    | ("w:personalCompose", "PersonalCompose")
    | ("w:personalReply", "PersonalReply")
    | ("w:printBodyTextBeforeHeader", "PrintBodyTextBeforeHeader")
    | ("w:printColBlack", "PrintColorBlackWhite")
    | ("w:printFormsData", "PrintFormsData")
    | ("w:printFractionalCharacterWidth", "PrintFractionalCharacterWidth")
    | ("w:printPostScriptOverText", "PrintPostScriptOverText")
    | ("w:printTwoOnOne", "PrintTwoOnOne")
    | ("w:qFormat", "PrimaryStyle")
    | ("w:relyOnVML", "RelyOnVml")
    | ("w:removeDateAndTime", "RemoveDateAndTime")
    | ("w:removePersonalInformation", "RemovePersonalInformation")
    | ("w:rtl", "RightToLeftText")
    | ("w:rtlGutter", "GutterOnRight")
    | ("w:saveFormsData", "SaveFormsData")
    | ("w:saveInvalidXml", "SaveInvalidXml")
    | ("w:savePreviewPicture", "SavePreviewPicture")
    | ("w:saveSubsetFonts", "SaveSubsetFonts")
    | ("w:saveXmlDataOnly", "SaveXmlDataOnly")
    | ("w:selectFldWithFirstOrLastChar", "SelectFieldWithFirstOrLastChar")
    | ("w:semiHidden", "SemiHidden")
    | ("w:shadow", "Shadow")
    | ("w:shapeLayoutLikeWW8", "ShapeLayoutLikeWord8")
    | ("w:showBreaksInFrames", "ShowBreaksInFrames")
    | ("w:showEnvelope", "ShowEnvelope")
    | ("w:showXMLTags", "ShowXmlTags")
    | ("w:showingPlcHdr", "ShowingPlaceholder")
    | ("w:sizeAuto", "AutomaticallySizeFormField")
    | ("w:smallCaps", "SmallCaps")
    | ("w:snapToGrid", "SnapToGrid")
    | ("w:spaceForUL", "SpaceForUnderline")
    | ("w:spacingInWholePoints", "SpacingInWholePoints")
    | ("w:specVanish", "SpecVanish")
    | ("w:splitPgBreakAndParaMark", "SplitPageBreakAndParagraphMark")
    | ("w:strictFirstAndLastChars", "StrictFirstAndLastChars")
    | ("w:strike", "Strike")
    | ("w:styleLockQFSet", "StyleLockStylesPart")
    | ("w:styleLockTheme", "StyleLockThemesPart")
    | ("w:subFontBySize", "SubFontBySize")
    | ("w:suppressAutoHyphens", "SuppressAutoHyphens")
    | ("w:suppressBottomSpacing", "SuppressBottomSpacing")
    | ("w:suppressLineNumbers", "SuppressLineNumbers")
    | ("w:suppressOverlap", "SuppressOverlap")
    | ("w:suppressSpBfAfterPgBrk", "SuppressSpacingBeforeAfterPageBreak")
    | ("w:suppressSpacingAtTopOfPage", "SuppressSpacingAtTopOfPage")
    | ("w:suppressTopSpacing", "SuppressTopSpacing")
    | ("w:suppressTopSpacingWP", "SuppressTopSpacingWordPerfect")
    | ("w:swapBordersFacingPages", "SwapBordersFacingPages")
    | ("w:tblHeader", "TableHeader")
    | ("w:tcFitText", "TableCellFitText")
    | ("w:temporary", "TemporarySdt")
    | ("w:titlePg", "TitlePage")
    | ("w:topLinePunct", "TopLinePunctuation")
    | ("w:trackRevisions", "TrackRevisions")
    | ("w:truncateFontHeightsLikeWP6", "TruncateFontHeightsLikeWordPerfect")
    | ("w:uiCompat97To2003", "UiCompatibleWith97To2003")
    | ("w:ulTrailSpace", "UnderlineTrailingSpaces")
    | ("w:underlineTabInNumList", "UnderlineTabInNumberingList")
    | ("w:unhideWhenUsed", "UnhideWhenUsed")
    | ("w:updateFields", "UpdateFieldsOnOpen")
    | ("w:useAltKinsokuLineBreakRules", "UseAltKinsokuLineBreakRules")
    | ("w:useAnsiKerningPairs", "UseAnsiKerningPairs")
    | ("w:useFELayout", "UseFarEastLayout")
    | ("w:useNormalStyleForList", "UseNormalStyleForList")
    | ("w:usePrinterMetrics", "UsePrinterMetrics")
    | ("w:useSingleBorderforContiguousCells", "UseSingleBorderForContiguousCells")
    | ("w:useWord2002TableStyleRules", "UseWord2002TableStyleRules")
    | ("w:useWord97LineBreakRules", "UseWord97LineBreakRules")
    | ("w:useXSLTWhenSaving", "UseXsltWhenSaving")
    | ("w:vanish", "Vanish")
    | ("w:viewMergedData", "ViewMergedData")
    | ("w:webHidden", "WebHidden")
    | ("w:widowControl", "WidowControl")
    | ("w:wordWrap", "WordWrap")
    | ("w:wpJustification", "WordPerfectJustification")
    | ("w:wpSpaceWidth", "WordPerfectSpaceWidth")
    | ("w:wrapTrailSpaces", "WrapTrailSpaces") => Some("KeepNext"),
    ("w:colDelim", "ColumnDelimiter")
    | ("w:column", "ColumnIndex")
    | ("w:kern", "Kern")
    | ("w:marH", "MarginHeight")
    | ("w:marW", "MarginWidth") => Some("Kern"),
    ("w:lang", "Languages") | ("w:themeFontLang", "ThemeFontLanguages") => Some("Languages"),
    ("w:marBottom", "BottomMarginDiv")
    | ("w:marLeft", "LeftMarginDiv")
    | ("w:marRight", "RightMarginDiv")
    | ("w:marTop", "TopMarginDiv") => Some("LeftMarginDiv"),
    ("c:hMode", "HeightMode")
    | ("c:wMode", "WidthMode")
    | ("c:xMode", "LeftMode")
    | ("c:yMode", "TopMode") => Some("LeftMode"),
    ("o:bottom", "BottomStroke")
    | ("o:column", "ColumnStroke")
    | ("o:left", "LeftStroke")
    | ("o:right", "RightStroke")
    | ("o:top", "TopStroke") => Some("LeftStroke"),
    ("m:intLim", "IntegralLimitLocation")
    | ("m:limLoc", "LimitLocation")
    | ("m:naryLim", "NaryLimitLocation") => Some("LimitLocation"),
    ("m:aln", "Alignment")
    | ("m:alnScr", "AlignScripts")
    | ("m:degHide", "HideDegree")
    | ("m:diff", "Differential")
    | ("m:dispDef", "DisplayDefaults")
    | ("m:grow", "GrowOperators")
    | ("m:hideBot", "HideBottom")
    | ("m:hideLeft", "HideLeft")
    | ("m:hideRight", "HideRight")
    | ("m:hideTop", "HideTop")
    | ("m:lit", "Literal")
    | ("m:maxDist", "MaxDistribution")
    | ("m:noBreak", "NoBreak")
    | ("m:nor", "NormalText")
    | ("m:objDist", "ObjectDistribution")
    | ("m:opEmu", "OperatorEmulator")
    | ("m:plcHide", "HidePlaceholder")
    | ("m:show", "ShowPhantom")
    | ("m:smallFrac", "SmallFraction")
    | ("m:strikeBLTR", "StrikeBottomLeftToTopRight")
    | ("m:strikeH", "StrikeHorizontal")
    | ("m:strikeTLBR", "StrikeTopLeftToBottomRight")
    | ("m:strikeV", "StrikeVertical")
    | ("m:subHide", "HideSubArgument")
    | ("m:supHide", "HideSuperArgument")
    | ("m:transp", "Transparent")
    | ("m:wrapRight", "WrapRight")
    | ("m:zeroAsc", "ZeroAscent")
    | ("m:zeroDesc", "ZeroDescent")
    | ("m:zeroWid", "ZeroWidth") => Some("Literal"),
    ("wne:macro", "MacroKeyboardCustomization") | ("wne:wll", "WllMacroKeyboardCustomization") => {
      Some("MacroKeyboardCustomization")
    }
    ("c:majorTickMark", "MajorTickMark") | ("c:minorTickMark", "MinorTickMark") => {
      Some("MajorTickMark")
    }
    ("w:bookFoldPrintingSheets", "BookFoldPrintingSheets")
    | ("w:hpsRaise", "PhoneticGuideRaise")
    | ("w:maxLength", "MaxLength") => Some("MaxLength"),
    ("dgm:chMax", "MaxNumberOfChildren") | ("dgm:chPref", "PreferredNumberOfChildren") => {
      Some("MaxNumberOfChildren")
    }
    ("x:mpMap", "MemberPropertiesMap") | ("x:x", "MemberPropertyIndex") => {
      Some("MemberPropertyIndex")
    }
    ("x:dimension", "SheetDimension") | ("x:mergeCell", "MergeCell") | ("x:oleSize", "OleSize") => {
      Some("MergeCell")
    }
    ("am3d:illuminance", "IlluminancePositiveRatio")
    | ("am3d:intensity", "IntensityPositiveRatio")
    | ("am3d:meterPerModelUnit", "MeterPerModelUnitPositiveRatio")
    | ("am3d:sz", "SzPositiveRatio") => Some("MeterPerModelUnitPositiveRatio"),
    ("w:moveFromRangeStart", "MoveFromRangeStart") | ("w:moveToRangeStart", "MoveToRangeStart") => {
      Some("MoveFromRangeStart")
    }
    ("w:noLineBreaksAfter", "NoLineBreaksAfterKinsoku")
    | ("w:noLineBreaksBefore", "NoLineBreaksBeforeKinsoku") => Some("NoLineBreaksAfterKinsoku"),
    ("a:norm", "Normal") | ("a:up", "UpVector") => Some("Normal"),
    ("cx:number", "NumberColorPosition") | ("cx:percent", "PercentageColorPosition") => {
      Some("NumberColorPosition")
    }
    ("w:consecutiveHyphenLimit", "ConsecutiveHyphenLimit") | ("w:numStart", "NumberingStart") => {
      Some("NumberingStart")
    }
    ("a:chOff", "ChildOffset") | ("a:off", "Offset") => Some("Offset"),
    ("dgm:bulletEnabled", "BulletEnabled") | ("dgm:orgChart", "OrganizationChart") => {
      Some("OrganizationChart")
    }
    ("p:origin", "Origin") | ("p:pos", "Position") => Some("Origin"),
    ("w:abstractNumId", "AbstractNumId")
    | ("w:activeRecord", "ActiveRecord")
    | ("w:checkErrors", "CheckErrors")
    | ("w:default", "DefaultDropDownListItemIndex")
    | ("w:displayHorizontalDrawingGridEvery", "DisplayHorizontalDrawingGrid")
    | ("w:displayVerticalDrawingGridEvery", "DisplayVerticalDrawingGrid")
    | ("w:gridAfter", "GridAfter")
    | ("w:gridBefore", "GridBefore")
    | ("w:gridSpan", "GridSpan")
    | ("w:id", "SdtId")
    | ("w:ilvl", "NumberingLevelReference")
    | ("w:lvlPicBulletId", "LevelPictureBulletId")
    | ("w:lvlRestart", "LevelRestart")
    | ("w:numId", "NumberingId")
    | ("w:numIdMacAtCleanup", "NumberingIdMacAtCleanup")
    | ("w:outlineLvl", "OutlineLevel")
    | ("w:pixelsPerInch", "PixelsPerInch")
    | ("w:result", "DropDownListSelection")
    | ("w:spacing", "Spacing")
    | ("w:start", "StartNumberingValue")
    | ("w:startOverride", "StartOverrideNumberingValue")
    | ("w:summaryLength", "SummaryLength")
    | ("w:tblStyleColBandSize", "TableStyleColumnBandSize")
    | ("w:tblStyleRowBandSize", "TableStyleRowBandSize")
    | ("w:tmGutter", "TextMakerGutter")
    | ("w:uiPriority", "UiPriority") => Some("OutlineLevel"),
    ("x:deletedField", "DeletedField")
    | ("x:functionGroup", "FunctionGroup")
    | ("x:member", "Member")
    | ("x:pageItem", "PageItem") => Some("PageItem"),
    ("w:addressFieldName", "AddressFieldName")
    | ("w:alias", "SdtAlias")
    | ("w:aliases", "Aliases")
    | ("w:altName", "AltName")
    | ("w:attachedSchema", "AttachedSchema")
    | ("w:basedOn", "BasedOn")
    | ("w:clickAndTypeStyle", "ClickAndTypeStyle")
    | ("w:connectString", "ConnectString")
    | ("w:dateFormat", "DateFormat")
    | ("w:decimalSymbol", "DecimalSymbol")
    | ("w:default", "DefaultTextBoxFormFieldString")
    | ("w:defaultTableStyle", "DefaultTableStyle")
    | ("w:description", "Description")
    | ("w:divId", "DivId")
    | ("w:docPart", "DocPartReference")
    | ("w:docPartCategory", "DocPartCategory")
    | ("w:docPartGallery", "DocPartGallery")
    | ("w:encoding", "WebPageEncoding")
    | ("w:entryMacro", "EntryMacro")
    | ("w:exitMacro", "ExitMacro")
    | ("w:format", "Format")
    | ("w:lid", "LanguageId")
    | ("w:link", "LinkedStyle")
    | ("w:listEntry", "ListEntryFormField")
    | ("w:listSeparator", "ListSeparator")
    | ("w:mailSubject", "MailSubject")
    | ("w:mappedName", "MappedName")
    | ("w:name", "AbstractNumDefinitionName")
    | ("w:name", "FrameName")
    | ("w:name", "Name")
    | ("w:name", "StyleName")
    | ("w:next", "NextParagraphStyle")
    | ("w:numStyleLink", "NumberingStyleLink")
    | ("w:pStyle", "ParagraphStyleId")
    | ("w:pStyle", "ParagraphStyleIdInLevel")
    | ("w:placeholder", "CustomXmlPlaceholder")
    | ("w:query", "Query")
    | ("w:rStyle", "RunStyle")
    | ("w:style", "StyleId")
    | ("w:styleLink", "StyleLink")
    | ("w:sz", "FrameSize")
    | ("w:table", "DataSourceTableName")
    | ("w:tag", "Tag")
    | ("w:tblCaption", "TableCaption")
    | ("w:tblDescription", "TableDescription")
    | ("w:tblStyle", "TableStyle")
    | ("w:udl", "UdlConnectionString") => Some("ParagraphStyleId"),
    ("c:holeSize", "HoleSize")
    | ("c:perspective", "Perspective")
    | ("c:size", "Size")
    | ("c:style", "Style")
    | ("c:thickness", "Thickness") => Some("Perspective"),
    ("x14:cacheField", "CacheField") | ("x14:pivotHierarchy", "PivotHierarchy") => {
      Some("PivotHierarchy")
    }
    ("x15:pivotTableReference", "PivotTableReference")
    | ("x15:timelineCacheRef", "TimelineCacheReference")
    | ("x15:timelineRef", "TimelineReference") => Some("PivotTableReference"),
    ("p14:nullEvt", "NullEventRecord")
    | ("p14:pauseEvt", "PauseEventRecord")
    | ("p14:playEvt", "PlayEventRecord")
    | ("p14:resumeEvt", "ResumeEventRecord")
    | ("p14:stopEvt", "StopEventRecord") => Some("PlayEventRecord"),
    ("am3d:lookAt", "LookAtPoint3D") | ("am3d:pos", "PosPoint3D") => Some("PosPoint3D"),
    ("a:pos", "Position")
    | ("a:pt", "Point")
    | ("m:pos", "Position")
    | ("m:vertJc", "VerticalJustification") => Some("Position"),
    ("am3d:postTrans", "PostTransVector3D")
    | ("am3d:preTrans", "PreTransVector3D")
    | ("am3d:up", "UpVector3D") => Some("PreTransVector3D"),
    ("visio:PublishedPage", "PublishedPage") | ("visio:RefreshableData", "RefreshableData") => {
      Some("PublishedPage")
    }
    ("p:push", "PushTransition") | ("p:wipe", "WipeTransition") => Some("PushTransition"),
    ("p:restoredLeft", "RestoredLeft") | ("p:restoredTop", "RestoredTop") => Some("RestoredLeft"),
    ("xr:xrrTrim", "RevExTrimmed") | ("xr:xrrUspt", "RevExUnsupported") => Some("RevExUnsupported"),
    ("c:overlap", "Overlap") | ("c:rotX", "RotateX") => Some("RotateX"),
    ("x:colHierarchyUsage", "ColumnHierarchyUsage")
    | ("x:rowHierarchyUsage", "RowHierarchyUsage") => Some("RowHierarchyUsage"),
    ("xne:col", "ColumnSortMapItem") | ("xne:row", "RowSortMapItem") => Some("RowSortMapItem"),
    ("m:cGp", "ColumnGap") | ("m:rSp", "RowSpacing") => Some("RowSpacing"),
    ("m:argSz", "ArgumentSize")
    | ("m:cGpRule", "ColumnGapRule")
    | ("m:count", "MatrixColumnCount")
    | ("m:rSpRule", "RowSpacingRule") => Some("RowSpacingRule"),
    ("w:nsid", "Nsid")
    | ("w:rsid", "Rsid")
    | ("w:rsidRoot", "RsidRoot")
    | ("w:tmpl", "TemplateCode") => Some("RsidRoot"),
    ("x:filter", "Filter") | ("x:name", "FontName") | ("x:rFont", "RunFont") => Some("RunFont"),
    ("a:blue", "Blue")
    | ("a:blueMod", "BlueModulation")
    | ("a:blueOff", "BlueOffset")
    | ("a:green", "Green")
    | ("a:greenMod", "GreenModulation")
    | ("a:greenOff", "GreenOffset")
    | ("a:lum", "Luminance")
    | ("a:lumMod", "LuminanceModulation")
    | ("a:lumOff", "LuminanceOffset")
    | ("a:red", "Red")
    | ("a:redMod", "RedModulation")
    | ("a:redOff", "RedOffset")
    | ("a:sat", "Saturation")
    | ("a:satMod", "SaturationModulation")
    | ("a:satOff", "SaturationOffset") => Some("Saturation"),
    ("a:sx", "ScaleX") | ("a:sy", "ScaleY") => Some("ScaleX"),
    ("x15:bounds", "BoundsTimelineRange") | ("x15:selection", "SelectionTimelineRange") => {
      Some("SelectionTimelineRange")
    }
    ("x14:axisColor", "BarAxisColor")
    | ("x14:borderColor", "BorderColor")
    | ("x14:color", "Color")
    | ("x14:colorAxis", "AxisColor")
    | ("x14:colorFirst", "FirstMarkerColor")
    | ("x14:colorHigh", "HighMarkerColor")
    | ("x14:colorLast", "LastMarkerColor")
    | ("x14:colorLow", "LowMarkerColor")
    | ("x14:colorMarkers", "MarkersColor")
    | ("x14:colorNegative", "NegativeColor")
    | ("x14:colorSeries", "SeriesColor")
    | ("x14:fillColor", "FillColor")
    | ("x14:negativeBorderColor", "NegativeBorderColor")
    | ("x14:negativeFillColor", "NegativeFillColor") => Some("SeriesColor"),
    ("oac:cxnSpMk", "ConnectorMoniker")
    | ("oac:graphicFrameMk", "GraphicFrameMoniker")
    | ("oac:grpSpMk", "GroupShapeMoniker")
    | ("oac:inkMk", "InkMoniker")
    | ("oac:picMk", "PictureMoniker")
    | ("oac:spMk", "ShapeMoniker") => Some("ShapeMoniker"),
    ("c:applyToEnd", "ApplyToEnd")
    | ("c:applyToFront", "ApplyToFront")
    | ("c:applyToSides", "ApplyToSides")
    | ("c:auto", "AutoLabeled")
    | ("c:autoTitleDeleted", "AutoTitleDeleted")
    | ("c:autoUpdate", "AutoUpdate")
    | ("c:bubble3D", "Bubble3D")
    | ("c:chartObject", "ChartObject")
    | ("c:data", "Data")
    | ("c:date1904", "Date1904")
    | ("c:delete", "Delete")
    | ("c:dispEq", "DisplayEquation")
    | ("c:dispRSqr", "DisplayRSquaredValue")
    | ("c:formatting", "Formatting")
    | ("c:invertIfNegative", "InvertIfNegative")
    | ("c:marker", "ShowMarker")
    | ("c:noEndCap", "NoEndCap")
    | ("c:noMultiLvlLbl", "NoMultiLevelLabels")
    | ("c:overlay", "Overlay")
    | ("c:plotVisOnly", "PlotVisibleOnly")
    | ("c:rAngAx", "RightAngleAxes")
    | ("c:roundedCorners", "RoundedCorners")
    | ("c:selection", "Selection")
    | ("c:showBubbleSize", "ShowBubbleSize")
    | ("c:showCatName", "ShowCategoryName")
    | ("c:showDLblsOverMax", "ShowDataLabelsOverMaximum")
    | ("c:showHorzBorder", "ShowHorizontalBorder")
    | ("c:showKeys", "ShowKeys")
    | ("c:showLeaderLines", "ShowLeaderLines")
    | ("c:showLegendKey", "ShowLegendKey")
    | ("c:showNegBubbles", "ShowNegativeBubbles")
    | ("c:showOutline", "ShowOutlineBorder")
    | ("c:showPercent", "ShowPercent")
    | ("c:showSerName", "ShowSeriesName")
    | ("c:showVal", "ShowValue")
    | ("c:showVertBorder", "ShowVerticalBorder")
    | ("c:smooth", "Smooth")
    | ("c:userInterface", "UserInterface")
    | ("c:varyColors", "VaryColors")
    | ("c:wireframe", "Wireframe") => Some("ShowLegendKey"),
    ("x14:slicer", "SlicerRef") | ("x14:slicerCache", "SlicerCache") => Some("SlicerRef"),
    ("p:charRg", "CharRange") | ("p:pRg", "ParagraphIndexRange") | ("p:sldRg", "SlideRange") => {
      Some("SlideRange")
    }
    ("p:snd", "Sound") | ("p:sndTgt", "SoundTarget") => Some("Sound"),
    ("msink:destinationLink", "DestinationLink") | ("msink:sourceLink", "SourceLink") => {
      Some("SourceLink")
    }
    ("oac:endCxn", "EndCxnConnection") | ("oac:stCxn", "StCxnConnection") => {
      Some("StCxnConnection")
    }
    ("a:endCxn", "EndConnection") | ("a:stCxn", "StartConnection") => Some("StartConnection"),
    ("wp:lineTo", "LineTo") | ("wp:start", "StartPoint") => Some("StartPoint"),
    ("a:end", "EndTime") | ("a:st", "StartTime") => Some("StartTime"),
    ("w:attachedTemplate", "AttachedTemplate")
    | ("w:dataSource", "DataSourceReference")
    | ("w:headerSource", "HeaderSource")
    | ("w:movie", "MovieReference")
    | ("w:printerSettings", "PrinterSettingsReference")
    | ("w:recipientData", "RecipientDataReference")
    | ("w:sourceFileName", "SourceFileReference")
    | ("w:src", "SourceReference")
    | ("w:subDoc", "SubDocumentReference") => Some("SubDocumentReference"),
    ("xlpcalc:subtotal", "SubtotalPivotItemSubtotal")
    | ("xlpcalc:subtotalLineItem", "SubtotalLineItemPivotItemSubtotal") => {
      Some("SubtotalPivotItemSubtotal")
    }
    ("p14:conveyor", "ConveyorTransition")
    | ("p14:ferris", "FerrisTransition")
    | ("p14:flip", "FlipTransition")
    | ("p14:gallery", "GalleryTransition")
    | ("p14:switch", "SwitchTransition") => Some("SwitchTransition"),
    ("am3d:sx", "SxRatio") | ("am3d:sy", "SyRatio") | ("am3d:sz", "SzRatio") => Some("SxRatio"),
    ("w:bottom", "BottomMargin")
    | ("w:end", "EndMargin")
    | ("w:left", "LeftMargin")
    | ("w:left", "TableCellLeftMargin")
    | ("w:right", "RightMargin")
    | ("w:right", "TableCellRightMargin")
    | ("w:start", "StartMargin")
    | ("w:tblCellSpacing", "TableCellSpacing")
    | ("w:tblInd", "TableIndentation")
    | ("w:tblW", "TableWidth")
    | ("w:tcW", "TableCellWidth")
    | ("w:top", "TopMargin")
    | ("w:wAfter", "WidthAfterTableRow")
    | ("w:wBefore", "WidthBeforeTableRow") => Some("TableCellWidth"),
    ("x:externalReference", "ExternalReference")
    | ("x:legacyDrawing", "LegacyDrawing")
    | ("x:legacyDrawingHF", "LegacyDrawingHeaderFooter")
    | ("x:picture", "Picture")
    | ("x:tablePart", "TablePart") => Some("TablePart"),
    ("p1912:pcntCmplt", "TaskProgressEventInfo")
    | ("p1912:pri", "TaskPriorityRecord")
    | ("p216:pcntCmplt", "TaskProgressEventInfo")
    | ("p216:pri", "TaskPriorityRecord") => Some("TaskProgressEventInfo"),
    ("t:Comment", "CommentAnchor") | ("t:Undo", "TaskUndo") => Some("TaskUndo"),
    ("w:hyphenationLines", "TextMakerHyphenationLines")
    | ("w:tmCommentsColor", "TextMakerCommentsColor")
    | ("w:tmCommentsPlace", "TextMakerCommentsPlace")
    | ("w:tmCommentsWidth", "TextMakerCommentsWidth")
    | ("w:tmFmtPref", "TextMakerFormatPreference")
    | ("w:tmLastPosFrameIdx", "TextMakerLastPositionFrameIndex")
    | ("w:tmLastPosIdx", "TextMakerLastPositionIndex")
    | ("w:tmLastPosPage", "TextMakerLastPositionPage")
    | ("w:tmLastPosPgfIdx", "TextMakerLastPositionParagraphIndex")
    | ("w:tmLastPosSelect", "TextMakerLastPositionSelection")
    | ("w:tmPrefOne", "TextMakerPreferenceOne")
    | ("w:tmPrefTwo", "TextMakerPreferenceTwo")
    | ("w:tmReviewColorDel", "TextMakerReviewDeletionColor")
    | ("w:tmReviewColorFmt", "TextMakerReviewFormatColor")
    | ("w:tmReviewColorIns", "TextMakerReviewInsertionColor")
    | ("w:tmReviewColorLn", "TextMakerReviewLineColor")
    | ("w:tmReviewEnabled", "TextMakerReviewEnabled")
    | ("w:tmReviewMarkDel", "TextMakerReviewDeletionMark")
    | ("w:tmReviewMarkFmt", "TextMakerReviewFormatMark")
    | ("w:tmReviewMarkIns", "TextMakerReviewInsertionMark")
    | ("w:tmReviewMarkLn", "TextMakerReviewLineMark")
    | ("w:tmReviewPrint", "TextMakerReviewPrint")
    | ("w:tmReviewShow", "TextMakerReviewShow")
    | ("w:tmReviewToolTip", "TextMakerReviewToolTip")
    | ("w:tmRevisionNum", "TextMakerRevisionNumber") => Some("TextMakerPreferenceOne"),
    ("p:strVal", "StringVariantValue") | ("p:tmAbs", "TimeAbsolute") => Some("TimeAbsolute"),
    ("a:alpha", "Alpha")
    | ("a:shade", "Shade")
    | ("a:tint", "Tint")
    | ("w14:alpha", "Alpha")
    | ("w14:defaultImageDpi", "DefaultImageDpi")
    | ("w14:hueMod", "HueModulation")
    | ("w14:lum", "Luminance")
    | ("w14:lumMod", "LuminanceModulation")
    | ("w14:lumOff", "LuminanceOffset")
    | ("w14:sat", "Saturation")
    | ("w14:satMod", "SaturationModulation")
    | ("w14:satOff", "SaturationOffset")
    | ("w14:shade", "Shade")
    | ("w14:tint", "Tint") => Some("Tint"),
    ("c16:uniqueID", "UniqueId") | ("c16:uniqueId", "UniqueIdChartUniqueId") => {
      Some("UniqueIdChartUniqueId")
    }
    ("p14:pan", "PanTransition") | ("p14:vortex", "VortexTransition") => Some("VortexTransition"),
    ("a:snd", "HyperlinkSound") | ("a:wavAudioFile", "WaveAudioFile") => Some("WaveAudioFile"),
    ("w:defaultTabStop", "DefaultTabStop")
    | ("w:drawingGridHorizontalOrigin", "DrawingGridHorizontalOrigin")
    | ("w:drawingGridHorizontalSpacing", "DrawingGridHorizontalSpacing")
    | ("w:drawingGridVerticalOrigin", "DrawingGridVerticalOrigin")
    | ("w:drawingGridVerticalSpacing", "DrawingGridVerticalSpacing")
    | ("w:w", "Width") => Some("Width"),
    ("xfpb:DXFComplement", "DxfComplement") | ("xfpb:xfComplement", "XfComplement") => {
      Some("XfComplement")
    }
    _ => None,
  }
}
pub(crate) fn text_child_xmlns(qname: &str) -> &'static [&'static str] {
  match qname {
    "x12ac:list" => &["x12ac"],
    _ => &[],
  }
}
pub(crate) fn resolve(type_name: Option<&str>, qname: &str, list: bool) -> Option<ValueShape> {
  let kind = type_name
    .and_then(|name| kind_by_type_and_qname(name, qname).or_else(|| kind_by_type_name(name)))
    .or_else(|| kind_by_qname(qname))?;
  Some(ValueShape { kind, list })
}

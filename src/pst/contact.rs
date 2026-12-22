//! Contact and distribution-list fields from an item's own properties
//! ([MS-OXOCNTC]), read through the PST's Name-to-ID map (#608).
//!
//! Each value is copied as stored; nothing is composed or guessed. A field
//! the item does not store, or stores empty, is absent, and `field_sources`
//! names the property every present field came from.

use std::collections::BTreeMap;

use crate::pst::appointment::{named, text, typed, Named};
use crate::pst::mapi::MapiValue;
use crate::pst::mapi_types::{decode_typed, TypedValue};
use crate::pst::named_properties::{
    NameToIdMap, NamedPropertyKey, PSETID_ADDRESS, PS_PUBLIC_STRINGS,
};
use crate::pst::property_context::{PropertyContext, UNRESOLVED_REFERENCE_STATUS};

const PTYP_STRING: u16 = 0x001f;
const PTYP_STRING8: u16 = 0x001e;
const PTYP_TIME: u16 = 0x0040;
const PTYP_MULTIPLE_STRING: u16 = 0x101f;
const PTYP_MULTIPLE_STRING8: u16 = 0x101e;
const PTYP_MULTIPLE_BINARY: u16 = 0x1102;

const FILE_UNDER: Named = named(PSETID_ADDRESS, 0x8005, "PidLidFileUnder");
const INSTANT_MESSAGING: Named = named(PSETID_ADDRESS, 0x8062, "PidLidInstantMessagingAddress");
const WEB_PAGE: Named = named(PSETID_ADDRESS, 0x802b, "PidLidHtml");
const DISTRIBUTION_LIST_NAME: Named = named(PSETID_ADDRESS, 0x8053, "PidLidDistributionListName");
const DISTRIBUTION_LIST_MEMBERS: Named =
    named(PSETID_ADDRESS, 0x8055, "PidLidDistributionListMembers");

/// The three e-mail slots ([MS-OXOCNTC] 2.2.1.2): display name, address
/// type and address.
const EMAIL_SLOTS: [(Named, Named, Named); 3] = [
    (
        named(PSETID_ADDRESS, 0x8080, "PidLidEmail1DisplayName"),
        named(PSETID_ADDRESS, 0x8082, "PidLidEmail1AddressType"),
        named(PSETID_ADDRESS, 0x8083, "PidLidEmail1EmailAddress"),
    ),
    (
        named(PSETID_ADDRESS, 0x8090, "PidLidEmail2DisplayName"),
        named(PSETID_ADDRESS, 0x8092, "PidLidEmail2AddressType"),
        named(PSETID_ADDRESS, 0x8093, "PidLidEmail2EmailAddress"),
    ),
    (
        named(PSETID_ADDRESS, 0x80a0, "PidLidEmail3DisplayName"),
        named(PSETID_ADDRESS, 0x80a2, "PidLidEmail3AddressType"),
        named(PSETID_ADDRESS, 0x80a3, "PidLidEmail3EmailAddress"),
    ),
];

/// One stored e-mail slot.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContactEmail {
    /// 1, 2 or 3.
    pub slot: u8,
    pub address: Option<String>,
    pub address_type: Option<String>,
    pub display_name: Option<String>,
}

/// A postal address as stored, part by part.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PostalAddress {
    pub street: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
}

impl PostalAddress {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Contact fields read from one item's properties.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ContactFields {
    pub display_name: Option<String>,
    pub given_name: Option<String>,
    pub middle_name: Option<String>,
    pub surname: Option<String>,
    pub name_prefix: Option<String>,
    pub generation: Option<String>,
    pub initials: Option<String>,
    pub nickname: Option<String>,
    pub file_as: Option<String>,
    pub company: Option<String>,
    pub department: Option<String>,
    pub job_title: Option<String>,
    pub office_location: Option<String>,
    pub business_phone: Option<String>,
    pub home_phone: Option<String>,
    pub mobile_phone: Option<String>,
    pub business_fax: Option<String>,
    pub emails: Vec<ContactEmail>,
    pub instant_messaging: Option<String>,
    pub web_page: Option<String>,
    /// `PidTagBirthday` as stored: a UTC time, not a calendar date.
    pub birthday_utc: Option<String>,
    pub home_address: Option<PostalAddress>,
    pub business_address: Option<PostalAddress>,
    pub distribution_list_name: Option<String>,
    /// How many members `PidLidDistributionListMembers` stores; the members
    /// themselves are not yet decoded.
    pub distribution_list_member_count: Option<usize>,
    pub categories: Vec<String>,
    /// Each present field and the property it came from.
    pub field_sources: BTreeMap<String, String>,
}

/// A standard (non-named) string property, Unicode first.
fn standard_text(context: &PropertyContext, id: u16, charset: Option<&str>) -> Option<String> {
    [PTYP_STRING, PTYP_STRING8].into_iter().find_map(|kind| {
        let tag = (u32::from(id) << 16) | u32::from(kind);
        let value = context
            .value(tag)
            .filter(|value| value.status != UNRESOLVED_REFERENCE_STATUS)?;
        let text = match &value.decoded {
            Some(MapiValue::String(text)) => text.clone(),
            _ => match decode_typed(tag, &value.raw, charset).0? {
                TypedValue::String(text) => text,
                _ => return None,
            },
        };
        clean(text)
    })
}

fn standard_time(context: &PropertyContext, id: u16) -> Option<String> {
    let tag = (u32::from(id) << 16) | u32::from(PTYP_TIME);
    let value = context
        .value(tag)
        .filter(|value| value.status != UNRESOLVED_REFERENCE_STATUS)?;
    match decode_typed(tag, &value.raw, None).0? {
        TypedValue::Time(time) => time.utc,
        _ => None,
    }
}

fn clean(value: String) -> Option<String> {
    let cleaned = value.trim_matches('\0').trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

/// `PidNameKeywords`: the item's categories, in stored order.
fn categories(
    context: &PropertyContext,
    names: &NameToIdMap,
    charset: Option<&str>,
) -> Vec<String> {
    let key = NamedPropertyKey::name(PS_PUBLIC_STRINGS, "Keywords");
    [PTYP_MULTIPLE_STRING, PTYP_MULTIPLE_STRING8]
        .into_iter()
        .find_map(|kind| {
            let tag = names.local_tag(&key, kind)?;
            let value = context
                .value(tag)
                .filter(|value| value.status != UNRESOLVED_REFERENCE_STATUS)?;
            match decode_typed(tag, &value.raw, charset).0? {
                TypedValue::MultipleString(values) => {
                    Some(values.into_iter().filter_map(clean).collect())
                }
                _ => None,
            }
        })
        .unwrap_or_default()
}

pub fn contact_fields(
    context: &PropertyContext,
    names: &NameToIdMap,
    charset: Option<&str>,
) -> ContactFields {
    let mut fields = ContactFields::default();
    let mut sources = BTreeMap::new();
    let mut standard = |field: &str, id: u16, property: &str| {
        let value = standard_text(context, id, charset);
        if value.is_some() {
            sources.insert(field.to_string(), format!("source:{property}"));
        }
        value
    };
    fields.display_name = standard("display_name", 0x3001, "PidTagDisplayName");
    fields.given_name = standard("given_name", 0x3a06, "PidTagGivenName");
    fields.middle_name = standard("middle_name", 0x3a44, "PidTagMiddleName");
    fields.surname = standard("surname", 0x3a11, "PidTagSurname");
    fields.name_prefix = standard("name_prefix", 0x3a45, "PidTagDisplayNamePrefix");
    fields.generation = standard("generation", 0x3a05, "PidTagGeneration");
    fields.initials = standard("initials", 0x3a0a, "PidTagInitials");
    fields.nickname = standard("nickname", 0x3a4f, "PidTagNickname");
    fields.company = standard("company", 0x3a16, "PidTagCompanyName");
    fields.department = standard("department", 0x3a18, "PidTagDepartmentName");
    fields.job_title = standard("job_title", 0x3a17, "PidTagTitle");
    fields.office_location = standard("office_location", 0x3a19, "PidTagOfficeLocation");
    fields.business_phone = standard("business_phone", 0x3a08, "PidTagBusinessTelephoneNumber");
    fields.home_phone = standard("home_phone", 0x3a09, "PidTagHomeTelephoneNumber");
    fields.mobile_phone = standard("mobile_phone", 0x3a1c, "PidTagMobileTelephoneNumber");
    fields.business_fax = standard("business_fax", 0x3a24, "PidTagBusinessFaxNumber");
    let mut address = |field: &str, parts: [(u16, &str); 5]| {
        let [street, city, state, postal_code, country] =
            ["street", "city", "state", "postal_code", "country"]
                .into_iter()
                .zip(parts)
                .map(|(part, (id, property))| standard(&format!("{field}.{part}"), id, property))
                .collect::<Vec<_>>()
                .try_into()
                .expect("five parts");
        let address = PostalAddress {
            street,
            city,
            state,
            postal_code,
            country,
        };
        (!address.is_empty()).then_some(address)
    };
    fields.home_address = address(
        "home_address",
        [
            (0x3a5d, "PidTagHomeAddressStreet"),
            (0x3a59, "PidTagHomeAddressCity"),
            (0x3a5c, "PidTagHomeAddressStateOrProvince"),
            (0x3a5b, "PidTagHomeAddressPostalCode"),
            (0x3a5a, "PidTagHomeAddressCountry"),
        ],
    );
    fields.business_address = address(
        "business_address",
        [
            (0x3a29, "PidTagStreetAddress"),
            (0x3a27, "PidTagLocality"),
            (0x3a28, "PidTagStateOrProvince"),
            (0x3a2a, "PidTagPostalCode"),
            (0x3a26, "PidTagCountry"),
        ],
    );

    let mut named_text = |field: &str, property: Named| {
        let value = text(context, names, property, charset).and_then(clean);
        if value.is_some() {
            sources.insert(field.to_string(), format!("source:{}", property.name));
        }
        value
    };
    fields.file_as = named_text("file_as", FILE_UNDER);
    fields.instant_messaging = named_text("instant_messaging", INSTANT_MESSAGING);
    fields.web_page = named_text("web_page", WEB_PAGE);
    fields.distribution_list_name = named_text("distribution_list_name", DISTRIBUTION_LIST_NAME);
    for (index, (display_name, address_type, address)) in EMAIL_SLOTS.into_iter().enumerate() {
        let slot = index as u8 + 1;
        let email = ContactEmail {
            slot,
            display_name: named_text(&format!("emails.{slot}.display_name"), display_name),
            address_type: named_text(&format!("emails.{slot}.address_type"), address_type),
            address: named_text(&format!("emails.{slot}.address"), address),
        };
        if email.address.is_some() || email.display_name.is_some() || email.address_type.is_some() {
            fields.emails.push(email);
        }
    }

    fields.birthday_utc = standard_time(context, 0x3a42);
    if fields.birthday_utc.is_some() {
        sources.insert(
            "birthday_utc".to_string(),
            "source:PidTagBirthday".to_string(),
        );
    }
    fields.distribution_list_member_count = match typed(
        context,
        names,
        DISTRIBUTION_LIST_MEMBERS,
        PTYP_MULTIPLE_BINARY,
        None,
    ) {
        Some(TypedValue::MultipleBinary(members)) => Some(members.len()),
        _ => None,
    };
    if fields.distribution_list_member_count.is_some() {
        sources.insert(
            "distribution_list_member_count".to_string(),
            format!("source:{}", DISTRIBUTION_LIST_MEMBERS.name),
        );
    }
    fields.categories = categories(context, names, charset);
    if !fields.categories.is_empty() {
        sources.insert(
            "categories".to_string(),
            "source:PidNameKeywords".to_string(),
        );
    }
    fields.field_sources = sources;
    fields
}

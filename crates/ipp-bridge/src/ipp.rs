use std::collections::HashMap;

pub mod ipp_op {
    pub const PRINT_JOB: u16 = 0x0002;
    pub const VALIDATE_JOB: u16 = 0x0004;
    pub const CREATE_JOB: u16 = 0x0005;
    pub const SEND_DOCUMENT: u16 = 0x0006;
    pub const CANCEL_JOB: u16 = 0x0008;
    pub const GET_JOB_ATTRIBUTES: u16 = 0x0009;
    pub const GET_JOBS: u16 = 0x000A;
    pub const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
}

#[derive(Debug, Clone)]
pub struct IppRequest {
    pub version_major: u8,
    pub version_minor: u8,
    pub operation_id: u16,
    pub request_id: i32,
    pub string_attributes: HashMap<String, String>,
    pub int_attributes: HashMap<String, i32>,
    pub page_ranges: Vec<(i32, i32)>,
    pub document_payload: Vec<u8>,
}

pub fn parse_ipp_request(data: &[u8]) -> Result<IppRequest, String> {
    if data.len() < 8 {
        return Err("IPP payload too short".to_string());
    }
    let version_major = data[0];
    let version_minor = data[1];
    let operation_id = u16::from_be_bytes([data[2], data[3]]);
    let request_id = i32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let mut string_attributes = HashMap::new();
    let mut int_attributes = HashMap::new();
    let mut page_ranges = Vec::new();
    let mut pos = 8usize;
    let mut last_name: Option<String> = None;

    while pos < data.len() {
        let tag = data[pos];
        pos += 1;
        if tag == 0x03 {
            // End-of-attributes tag
            break;
        }
        if tag <= 0x0F {
            // Delimiter tag
            last_name = None;
            continue;
        }
        if pos + 2 > data.len() {
            break;
        }
        let name_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + name_len + 2 > data.len() {
            break;
        }
        let name = if name_len > 0 {
            let s = String::from_utf8_lossy(&data[pos..pos + name_len]).into_owned();
            last_name = Some(s.clone());
            s
        } else {
            last_name.clone().unwrap_or_default()
        };
        pos += name_len;
        let val_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + val_len > data.len() {
            break;
        }
        let val = &data[pos..pos + val_len];
        pos += val_len;

        match tag {
            0x21 | 0x23 if val.len() >= 4 => {
                let n = i32::from_be_bytes([val[0], val[1], val[2], val[3]]);
                int_attributes.insert(name, n);
            }
            0x33 if val.len() >= 8 => {
                let lower = i32::from_be_bytes([val[0], val[1], val[2], val[3]]);
                let upper = i32::from_be_bytes([val[4], val[5], val[6], val[7]]);
                if name.eq_ignore_ascii_case("page-ranges") && lower >= 1 && upper >= lower {
                    page_ranges.push((lower, upper));
                }
            }
            0x41 | 0x42 | 0x44 | 0x45 | 0x47 | 0x48 | 0x49 => {
                let s = String::from_utf8_lossy(val).into_owned();
                string_attributes.insert(name, s);
            }
            _ => {}
        }
    }

    let document_payload = if pos < data.len() {
        data[pos..].to_vec()
    } else {
        Vec::new()
    };

    Ok(IppRequest {
        version_major,
        version_minor,
        operation_id,
        request_id,
        string_attributes,
        int_attributes,
        page_ranges,
        document_payload,
    })
}

fn write_header(buf: &mut Vec<u8>, major: u8, minor: u8, status_code: u16, request_id: i32) {
    buf.push(major);
    buf.push(minor);
    buf.extend_from_slice(&status_code.to_be_bytes());
    buf.extend_from_slice(&request_id.to_be_bytes());
}

fn write_attr(buf: &mut Vec<u8>, tag: u8, name: &str, val: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
    buf.extend_from_slice(name.as_bytes());
    buf.extend_from_slice(&(val.len() as u16).to_be_bytes());
    buf.extend_from_slice(val);
}

fn write_str(buf: &mut Vec<u8>, tag: u8, name: &str, val: &str) {
    write_attr(buf, tag, name, val.as_bytes());
}

fn write_int(buf: &mut Vec<u8>, tag: u8, name: &str, val: i32) {
    write_attr(buf, tag, name, &val.to_be_bytes());
}

fn write_op_header(buf: &mut Vec<u8>) {
    buf.push(0x01); // operation-attributes-tag
    write_str(buf, 0x47, "attributes-charset", "utf-8");
    write_str(buf, 0x48, "attributes-natural-language", "ru-ru");
}

pub fn build_empty_ok_response(major: u8, minor: u8, request_id: i32, status_code: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(96);
    write_header(&mut buf, major, minor, status_code, request_id);
    write_op_header(&mut buf);
    buf.push(0x03); // end-of-attributes-tag
    buf
}

pub fn build_job_response(
    major: u8,
    minor: u8,
    request_id: i32,
    job_id: i32,
    job_state: i32,
    base_uri: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(256);
    write_header(&mut buf, major, minor, 0x0000, request_id);
    write_op_header(&mut buf);
    buf.push(0x02); // job-attributes-tag
    let job_uri = format!("{base_uri}/jobs/{job_id}");
    write_str(&mut buf, 0x45, "job-uri", &job_uri);
    write_int(&mut buf, 0x21, "job-id", job_id);
    write_int(&mut buf, 0x23, "job-state", job_state);
    let reason = match job_state {
        9 => "job-completed-successfully",
        7 => "job-canceled-by-user",
        5 => "job-printing",
        _ => "none",
    };
    write_str(&mut buf, 0x44, "job-state-reasons", reason);
    buf.push(0x03);
    buf
}

pub fn build_get_printer_attributes_response(
    major: u8,
    minor: u8,
    request_id: i32,
    printer_uri: &str,
    printer_state: i32,
    state_reasons: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(1024);
    write_header(&mut buf, major, minor, 0x0000, request_id);
    write_op_header(&mut buf);
    buf.push(0x04); // printer-attributes-tag
    write_str(&mut buf, 0x45, "printer-uri-supported", printer_uri);
    write_str(&mut buf, 0x44, "uri-security-supported", "none");
    write_str(&mut buf, 0x44, "uri-authentication-supported", "none");
    write_str(&mut buf, 0x42, "printer-name", "Canon LBP2900");
    write_str(&mut buf, 0x41, "printer-make-and-model", "Canon LBP2900 Win11 CAPT");
    write_int(&mut buf, 0x23, "printer-state", printer_state);
    write_str(&mut buf, 0x44, "printer-state-reasons", state_reasons);
    write_str(&mut buf, 0x44, "ipp-versions-supported", "1.1");
    write_str(&mut buf, 0x44, "", "2.0");
    write_int(&mut buf, 0x23, "operations-supported", 0x0002);
    write_int(&mut buf, 0x23, "", 0x0004);
    write_int(&mut buf, 0x23, "", 0x0005);
    write_int(&mut buf, 0x23, "", 0x0006);
    write_int(&mut buf, 0x23, "", 0x0008);
    write_int(&mut buf, 0x23, "", 0x0009);
    write_int(&mut buf, 0x23, "", 0x000A);
    write_int(&mut buf, 0x23, "", 0x000B);
    write_str(&mut buf, 0x47, "charset-configured", "utf-8");
    write_str(&mut buf, 0x47, "charset-supported", "utf-8");
    write_str(&mut buf, 0x48, "natural-language-configured", "ru-ru");
    write_str(&mut buf, 0x48, "generated-natural-language-supported", "ru-ru");
    write_str(&mut buf, 0x49, "document-format-default", "application/pdf");
    write_str(&mut buf, 0x49, "document-format-supported", "application/pdf");
    write_str(&mut buf, 0x49, "", "image/pwg-raster");
    write_str(&mut buf, 0x49, "", "image/urf");
    write_str(&mut buf, 0x49, "", "image/png");
    write_str(&mut buf, 0x49, "", "image/jpeg");
    write_str(&mut buf, 0x49, "", "application/octet-stream");
    write_str(&mut buf, 0x49, "", "text/plain");
    write_attr(&mut buf, 0x22, "color-supported", &[0]);
    write_attr(&mut buf, 0x22, "printer-is-accepting-jobs", &[1]);
    write_int(&mut buf, 0x21, "queued-job-count", 0);
    write_str(&mut buf, 0x44, "pdl-override-supported", "attempted");
    write_str(&mut buf, 0x44, "media-default", "iso_a4_210x297mm");
    write_str(&mut buf, 0x44, "media-supported", "iso_a4_210x297mm");
    write_str(&mut buf, 0x44, "", "iso_a5_148x210mm");
    write_str(&mut buf, 0x44, "", "na_letter_8.5x11in");
    write_str(&mut buf, 0x44, "", "na_legal_8.5x14in");
    write_str(&mut buf, 0x44, "", "jis_b5_182x257mm");
    write_str(&mut buf, 0x44, "sides-default", "one-sided");
    write_str(&mut buf, 0x44, "sides-supported", "one-sided");
    write_str(&mut buf, 0x44, "", "two-sided-long-edge");
    write_str(&mut buf, 0x44, "", "two-sided-short-edge");
    write_attr(&mut buf, 0x33, "copies-supported", &[0, 0, 0, 1, 0, 0, 0, 99]);
    write_attr(&mut buf, 0x22, "page-ranges-supported", &[1]);
    write_int(&mut buf, 0x21, "copies-default", 1);
    write_attr(&mut buf, 0x32, "printer-resolution-default", &[0, 0, 2, 0x58, 0, 0, 2, 0x58, 3]);
    write_attr(&mut buf, 0x32, "printer-resolution-supported", &[0, 0, 2, 0x58, 0, 0, 2, 0x58, 3]);
    buf.push(0x03);
    buf
}

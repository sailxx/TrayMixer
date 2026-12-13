use std::{mem::size_of, ptr, slice};

use schannel::{
    RawPointer,
    cert_context::CertContext,
    schannel_cred::{Direction, Protocol, SchannelCred},
};
use sha2::{Digest, Sha256};
use windows::{
    Win32::{
        Foundation::{FILETIME, HLOCAL, LocalFree, SYSTEMTIME},
        Security::Cryptography::*,
        System::{SystemInformation::GetSystemTimeAsFileTime, Time::FileTimeToSystemTime},
    },
    core::{Error, HSTRING, PCWSTR, PWSTR, w},
};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut buffer = [0; N];
    unsafe { BCryptGenRandom(None, &mut buffer, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()? };
    Ok(buffer)
}

pub(super) struct IdentityData {
    pub credentials: SchannelCred,
    pub pin: [u8; 32],
    pub token: [u8; 32],
    _certificate: CertContext,
    _key: TemporaryKey,
}

impl Drop for IdentityData {
    fn drop(&mut self) {
        clear(&mut self.token);
    }
}

impl IdentityData {
    pub fn from_saved(saved: &[u8]) -> Result<Self> {
        let plaintext = dpapi(saved, false)?;
        let (token, pfx) = plaintext
            .0
            .split_at_checked(32)
            .ok_or("Invalid remote identity")?;
        if pfx.is_empty() {
            return Err("Missing certificate in remote identity".into());
        }
        let (certificate, key) = import_identity(pfx)?;
        let pin = Sha256::digest(certificate.to_der()).into();
        let credentials = SchannelCred::builder()
            .enabled_protocols(&[Protocol::Tls12])
            .cert(certificate.clone())
            .acquire(Direction::Inbound)?;
        Ok(Self {
            credentials,
            pin,
            token: token.try_into()?,
            _certificate: certificate,
            _key: key,
        })
    }
}

pub(super) fn new_saved() -> Result<Vec<u8>> {
    let pfx = new_pfx()?;
    let mut material = Secret(Vec::with_capacity(32 + pfx.0.len()));
    let mut token: [u8; 32] = random()?;
    material.0.extend_from_slice(&token);
    clear(&mut token);
    material.0.extend_from_slice(&pfx.0);
    Ok(std::mem::take(&mut dpapi(&material.0, true)?.0))
}

struct CertStore(HCERTSTORE);

impl Drop for CertStore {
    fn drop(&mut self) {
        let _ = unsafe { CertCloseStore(Some(self.0), 0) };
    }
}

struct Cert(*mut CERT_CONTEXT);

impl Drop for Cert {
    fn drop(&mut self) {
        let _ = unsafe { CertFreeCertificateContext(Some(self.0)) };
    }
}

struct CngObject(NCRYPT_HANDLE);

impl Drop for CngObject {
    fn drop(&mut self) {
        let _ = unsafe { NCryptFreeObject(self.0) };
    }
}

struct TemporaryKey(NCRYPT_KEY_HANDLE);

impl Drop for TemporaryKey {
    fn drop(&mut self) {
        unsafe {
            if NCryptDeleteKey(self.0, NCRYPT_SILENT_FLAG.0).is_err() {
                let _ = NCryptFreeObject(NCRYPT_HANDLE(self.0.0));
            }
        }
    }
}

struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        clear(&mut self.0);
    }
}

fn clear(bytes: &mut [u8]) {
    for byte in bytes {
        // The volatile writes keep a release build from dropping the clear.
        unsafe { ptr::write_volatile(byte, 0) };
    }
}

fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

fn dpapi(input: &[u8], protect: bool) -> Result<Secret> {
    let input = blob(input)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )?;
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )?;
        }
        let output_bytes = slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let data = Secret(output_bytes.to_vec());
        clear(output_bytes);
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(data)
    }
}

fn import_identity(pfx: &[u8]) -> Result<(CertContext, TemporaryKey)> {
    unsafe {
        let store = CertStore(PFXImportCertStore(
            &blob(pfx)?,
            w!(""),
            CRYPT_USER_KEYSET | PKCS12_ALWAYS_CNG_KSP,
        )?);
        let certificate = Cert(CertEnumCertificatesInStore(store.0, None));
        if certificate.0.is_null() {
            return Err(Error::from_thread().into());
        }
        let key = imported_key(&certificate)?;
        let handle = CertDuplicateCertificateContext(Some(certificate.0));
        if handle.is_null() {
            return Err(Error::from_thread().into());
        }
        Ok((CertContext::from_ptr(handle.cast()), key))
    }
}

fn imported_key(certificate: &Cert) -> Result<TemporaryKey> {
    let mut size = 0;
    unsafe {
        CertGetCertificateContextProperty(
            certificate.0,
            CERT_KEY_PROV_INFO_PROP_ID,
            None,
            &mut size,
        )?;
        if (size as usize) < size_of::<CRYPT_KEY_PROV_INFO>() {
            return Err("Invalid remote key provider".into());
        }
        let mut properties = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
        CertGetCertificateContextProperty(
            certificate.0,
            CERT_KEY_PROV_INFO_PROP_ID,
            Some(properties.as_mut_ptr().cast()),
            &mut size,
        )?;
        let info = &*properties.as_ptr().cast::<CRYPT_KEY_PROV_INFO>();
        if info.dwProvType != 0 || info.pwszContainerName.is_null() || info.pwszProvName.is_null() {
            return Err("Missing Windows CNG key provider".into());
        }
        let mut provider = NCRYPT_PROV_HANDLE::default();
        NCryptOpenStorageProvider(&mut provider, PCWSTR(info.pwszProvName.0), 0)?;
        let _provider = CngObject(NCRYPT_HANDLE(provider.0));
        let mut key = NCRYPT_KEY_HANDLE::default();
        NCryptOpenKey(
            provider,
            &mut key,
            PCWSTR(info.pwszContainerName.0),
            CERT_KEY_SPEC(info.dwKeySpec),
            NCRYPT_SILENT_FLAG,
        )?;
        Ok(TemporaryKey(key))
    }
}
fn new_pfx() -> Result<Secret> {
    unsafe {
        let mut provider = NCRYPT_PROV_HANDLE::default();
        NCryptOpenStorageProvider(&mut provider, MS_KEY_STORAGE_PROVIDER, 0)?;
        let _provider = CngObject(NCRYPT_HANDLE(provider.0));

        let name = u128::from_ne_bytes(random()?);
        let container = HSTRING::from(format!("TrayMixer-Remote-Export-{name:032x}"));
        let mut key = NCRYPT_KEY_HANDLE::default();
        NCryptCreatePersistedKey(
            provider,
            &mut key,
            BCRYPT_RSA_ALGORITHM,
            &container,
            CERT_KEY_SPEC(0),
            NCRYPT_SILENT_FLAG,
        )?;
        let _key = TemporaryKey(key);
        let key_handle = NCRYPT_HANDLE(key.0);
        NCryptSetProperty(
            key_handle,
            NCRYPT_LENGTH_PROPERTY,
            &2048_u32.to_ne_bytes(),
            NCRYPT_FLAGS(0),
        )?;
        NCryptSetProperty(
            key_handle,
            NCRYPT_EXPORT_POLICY_PROPERTY,
            &(NCRYPT_ALLOW_EXPORT_FLAG | NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG).to_ne_bytes(),
            NCRYPT_FLAGS(0),
        )?;
        NCryptFinalizeKey(key, NCRYPT_FLAGS(0))?;

        let mut name_bytes = 0;
        CertStrToNameW(
            X509_ASN_ENCODING,
            w!("CN=TrayMixer"),
            CERT_X500_NAME_STR,
            None,
            None,
            &mut name_bytes,
            None,
        )?;
        let mut name = vec![0; name_bytes as usize];
        CertStrToNameW(
            X509_ASN_ENCODING,
            w!("CN=TrayMixer"),
            CERT_X500_NAME_STR,
            None,
            Some(name.as_mut_ptr()),
            &mut name_bytes,
            None,
        )?;
        let signature = CRYPT_ALGORITHM_IDENTIFIER {
            pszObjId: windows::core::PSTR(szOID_RSA_SHA256RSA.0.cast_mut()),
            ..Default::default()
        };
        let mut start = SYSTEMTIME::default();
        let mut end = SYSTEMTIME::default();
        let now = GetSystemTimeAsFileTime();
        let ticks = ((now.dwHighDateTime as u64) << 32) | now.dwLowDateTime as u64;
        FileTimeToSystemTime(&file_time(ticks - 5 * 60 * 10_000_000), &mut start)?;
        FileTimeToSystemTime(
            &file_time(ticks + 3652 * 24 * 60 * 60 * 10_000_000),
            &mut end,
        )?;

        // DER BIT STRING with both digitalSignature and keyEncipherment set.
        let mut usage = [0x03, 0x02, 0x05, 0xa0];
        let mut extension = CERT_EXTENSION {
            pszObjId: windows::core::PSTR(szOID_KEY_USAGE.0.cast_mut()),
            fCritical: true.into(),
            Value: CRYPT_INTEGER_BLOB {
                cbData: usage.len() as u32,
                pbData: usage.as_mut_ptr(),
            },
        };
        let extensions = CERT_EXTENSIONS {
            cExtension: 1,
            rgExtension: &mut extension,
        };
        // PFXExportCertStoreEx resolves the provider and private key by name.
        // Delete the temporary CNG key after Windows exports it to the DPAPI payload.
        let key_info = CRYPT_KEY_PROV_INFO {
            pwszContainerName: PWSTR(container.as_ptr().cast_mut()),
            pwszProvName: PWSTR(MS_KEY_STORAGE_PROVIDER.0.cast_mut()),
            ..Default::default()
        };
        let certificate = Cert(CertCreateSelfSignCertificate(
            Some(HCRYPTPROV_OR_NCRYPT_KEY_HANDLE(key.0)),
            &blob(&name)?,
            CERT_CREATE_SELFSIGN_FLAGS(0),
            Some(&key_info),
            Some(&signature),
            Some(&start),
            Some(&end),
            Some(&extensions),
        ));
        if certificate.0.is_null() {
            return Err(Error::from_thread().into());
        }
        let store = CertStore(CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            CERT_QUERY_ENCODING_TYPE(0),
            None,
            CERT_OPEN_STORE_FLAGS(0),
            None,
        )?);
        CertAddCertificateContextToStore(Some(store.0), certificate.0, CERT_STORE_ADD_NEW, None)?;
        let flags =
            EXPORT_PRIVATE_KEYS | REPORT_NO_PRIVATE_KEY | REPORT_NOT_ABLE_TO_EXPORT_PRIVATE_KEY;
        let mut output = CRYPT_INTEGER_BLOB::default();
        PFXExportCertStoreEx(store.0, &mut output, w!(""), ptr::null(), flags)?;
        let mut pfx = Secret(vec![0; output.cbData as usize]);
        output.pbData = pfx.0.as_mut_ptr();
        PFXExportCertStoreEx(store.0, &mut output, w!(""), ptr::null(), flags)?;
        pfx.0.truncate(output.cbData as usize);
        Ok(pfx)
    }
}

fn file_time(ticks: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

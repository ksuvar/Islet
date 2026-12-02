//! HTTPS for the phone server: Schannel (TLS 1.2, the system's TLS stack) with a self-signed certificate
//! made once per install. The RSA-2048 key is a persisted CNG key in the user's key store ("Islet.LAN");
//! the certificate (SHA-256, serverAuth EKU, ~800 days, renewed 30 days before it ends) is kept as DER in
//! `%APPDATA%\Islet\phone\lan-cert.der`. Phones accept it once ("proceed"), as with any LAN device.
//!
//! [`TlsConn`] is a blocking `Read + Write` stream over a `TcpStream` (`http::Conn`), one per connection.
//! shortcut: no close_notify on shutdown; every response carries Content-Length, so truncation is detected.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authentication::Identity::*;
use windows::Win32::Security::Credentials::SecHandle;
use windows::Win32::Security::Cryptography::*;
use windows::core::{PCWSTR, PSTR, PWSTR, w};

const KEY_NAME: PCWSTR = w!("Islet.LAN");
/// 800 days: under the 825-day limit some phones enforce for server certificates.
const VALID_DAYS: u64 = 800;
const RENEW_DAYS: u64 = 30;
const DAY_100NS: u64 = 86_400 * 10_000_000;

/// A certificate context (freed on drop).
pub struct Cert(*const CERT_CONTEXT);
// The context is immutable after creation and CryptoAPI contexts may be used from any thread.
unsafe impl Send for Cert {}
unsafe impl Sync for Cert {}

impl Drop for Cert {
    fn drop(&mut self) {
        unsafe {
            let _ = CertFreeCertificateContext(Some(self.0));
        }
    }
}

impl Cert {
    /// SHA-256 of the DER certificate (what a phone shows as its fingerprint).
    pub fn fingerprint(&self) -> String {
        let der = unsafe { std::slice::from_raw_parts((*self.0).pbCertEncoded, (*self.0).cbCertEncoded as usize) };
        super::auth::sha256_hex(der)
    }
}

fn cert_path() -> PathBuf {
    crate::log::data_dir().join("phone").join("lan-cert.der")
}

fn now_100ns() -> u64 {
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn systemtime(t100: u64) -> SYSTEMTIME {
    let ft = FILETIME { dwLowDateTime: t100 as u32, dwHighDateTime: (t100 >> 32) as u32 };
    let mut st = SYSTEMTIME::default();
    unsafe {
        let _ = windows::Win32::System::Time::FileTimeToSystemTime(&ft, &mut st);
    }
    st
}

fn prov_info() -> CRYPT_KEY_PROV_INFO {
    CRYPT_KEY_PROV_INFO {
        pwszContainerName: PWSTR(KEY_NAME.as_ptr() as *mut u16),
        pwszProvName: PWSTR(MS_KEY_STORAGE_PROVIDER.as_ptr() as *mut u16),
        dwProvType: 0,
        dwFlags: CRYPT_KEY_FLAGS(0),
        cProvParam: 0,
        rgProvParam: std::ptr::null_mut(),
        dwKeySpec: AT_KEYEXCHANGE.0,
    }
}

/// The stored certificate when it is still good for `RENEW_DAYS` and its key exists, else a new one.
pub fn load_or_create() -> windows::core::Result<Cert> {
    if let Ok(der) = std::fs::read(cert_path())
        && let Some(c) = from_der(&der)
    {
        return Ok(c);
    }
    create()
}

fn from_der(der: &[u8]) -> Option<Cert> {
    unsafe {
        let ctx = CertCreateCertificateContext(X509_ASN_ENCODING, der);
        if ctx.is_null() {
            return None;
        }
        let cert = Cert(ctx);
        let na = (*(*ctx).pCertInfo).NotAfter;
        let not_after = ((na.dwHighDateTime as u64) << 32) | na.dwLowDateTime as u64;
        if not_after < now_100ns() + RENEW_DAYS * DAY_100NS || !key_exists() {
            return None;
        }
        let info = prov_info();
        CertSetCertificateContextProperty(ctx, CERT_KEY_PROV_INFO_PROP_ID, 0, Some(&info as *const _ as _)).ok()?;
        Some(cert)
    }
}

fn key_exists() -> bool {
    unsafe {
        let mut prov = NCRYPT_PROV_HANDLE::default();
        if NCryptOpenStorageProvider(&mut prov, MS_KEY_STORAGE_PROVIDER, 0).is_err() {
            return false;
        }
        let mut key = NCRYPT_KEY_HANDLE::default();
        let ok = NCryptOpenKey(prov, &mut key, KEY_NAME, CERT_KEY_SPEC(0), NCRYPT_FLAGS(0)).is_ok();
        if ok {
            let _ = NCryptFreeObject(key.into());
        }
        let _ = NCryptFreeObject(prov.into());
        ok
    }
}

/// New key + self-signed certificate, saved for the next start.
fn create() -> windows::core::Result<Cert> {
    unsafe {
        let mut prov = NCRYPT_PROV_HANDLE::default();
        NCryptOpenStorageProvider(&mut prov, MS_KEY_STORAGE_PROVIDER, 0)?;
        let mut key = NCRYPT_KEY_HANDLE::default();
        let made = NCryptCreatePersistedKey(prov, &mut key, BCRYPT_RSA_ALGORITHM, KEY_NAME, AT_KEYEXCHANGE, NCRYPT_OVERWRITE_KEY_FLAG)
            .and_then(|_| NCryptSetProperty(key.into(), NCRYPT_LENGTH_PROPERTY, &2048u32.to_le_bytes(), NCRYPT_FLAGS(0)))
            .and_then(|_| NCryptFinalizeKey(key, NCRYPT_FLAGS(0)));
        let _ = NCryptFreeObject(prov.into());
        if let Err(e) = made {
            if !key.is_invalid() {
                let _ = NCryptFreeObject(key.into());
            }
            return Err(e);
        }

        // Subject / issuer "CN=Islet".
        let mut len = 0u32;
        CertStrToNameW(X509_ASN_ENCODING, w!("CN=Islet"), CERT_X500_NAME_STR, None, None, &mut len, None)?;
        let mut name = vec![0u8; len as usize];
        CertStrToNameW(X509_ASN_ENCODING, w!("CN=Islet"), CERT_X500_NAME_STR, None, Some(name.as_mut_ptr()), &mut len, None)?;
        let name_blob = CRYPT_INTEGER_BLOB { cbData: len, pbData: name.as_mut_ptr() };

        // DER values: EKU = SEQUENCE { serverAuth }, SAN = SEQUENCE { dNSName "islet.local" }.
        let mut eku: [u8; 12] = [0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
        let mut san: Vec<u8> = [0x30, 0x0d, 0x82, 0x0b].iter().copied().chain(*b"islet.local").collect();
        let mut exts = [
            CERT_EXTENSION { pszObjId: PSTR(c"2.5.29.37".as_ptr() as *mut u8), fCritical: false.into(), Value: CRYPT_INTEGER_BLOB { cbData: eku.len() as u32, pbData: eku.as_mut_ptr() } },
            CERT_EXTENSION { pszObjId: PSTR(c"2.5.29.17".as_ptr() as *mut u8), fCritical: false.into(), Value: CRYPT_INTEGER_BLOB { cbData: san.len() as u32, pbData: san.as_mut_ptr() } },
        ];
        let ext = CERT_EXTENSIONS { cExtension: exts.len() as u32, rgExtension: exts.as_mut_ptr() };
        let alg = CRYPT_ALGORITHM_IDENTIFIER { pszObjId: PSTR(c"1.2.840.113549.1.1.11".as_ptr() as *mut u8), Parameters: CRYPT_INTEGER_BLOB::default() };
        let now = now_100ns();
        let (start, end) = (systemtime(now - DAY_100NS), systemtime(now + VALID_DAYS * DAY_100NS));
        let info = prov_info();
        let ctx = CertCreateSelfSignCertificate(
            Some(HCRYPTPROV_OR_NCRYPT_KEY_HANDLE(key.0)),
            &name_blob,
            CERT_CREATE_SELFSIGN_FLAGS(0),
            Some(&info),
            Some(&alg),
            Some(&start),
            Some(&end),
            Some(&ext),
        );
        let _ = NCryptFreeObject(key.into());
        if ctx.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let cert = Cert(ctx);
        let der = std::slice::from_raw_parts((*ctx).pbCertEncoded, (*ctx).cbCertEncoded as usize);
        let p = cert_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&p, der) {
            crate::log_warn!("phone: cannot save the certificate: {e}");
        }
        crate::log_info!("phone: new LAN certificate {}", &cert.fingerprint()[..16]);
        Ok(cert)
    }
}

/// Schannel server credentials for one certificate (freed on drop).
pub struct Creds {
    h: SecHandle,
    _cert: Cert,
}
unsafe impl Send for Creds {}
unsafe impl Sync for Creds {}

impl Drop for Creds {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeCredentialsHandle(&self.h);
        }
    }
}

impl Creds {
    pub fn new(cert: Cert) -> windows::core::Result<Self> {
        let mut certs = [cert.0 as *mut CERT_CONTEXT];
        let sc = SCHANNEL_CRED {
            dwVersion: SCHANNEL_CRED_VERSION,
            cCreds: 1,
            paCred: certs.as_mut_ptr(),
            grbitEnabledProtocols: SP_PROT_TLS1_2_SERVER,
            dwFlags: SCH_USE_STRONG_CRYPTO | SCH_CRED_NO_SYSTEM_MAPPER,
            ..Default::default()
        };
        let mut h = SecHandle::default();
        unsafe { AcquireCredentialsHandleW(PCWSTR::null(), UNISP_NAME_W, SECPKG_CRED_INBOUND, None, Some(&sc as *const _ as _), None, None, &mut h, None)? };
        Ok(Self { h, _cert: cert })
    }
}

/// A server-side TLS stream.
pub struct TlsConn {
    tcp: TcpStream,
    ctx: SecHandle,
    sizes: SecPkgContext_StreamSizes,
    /// Received, not yet decrypted bytes.
    enc: Vec<u8>,
    /// Decrypted, not yet read bytes (from `pos`).
    plain: Vec<u8>,
    pos: usize,
    eof: bool,
}
// The security context belongs to this stream alone and moves with it.
unsafe impl Send for TlsConn {}

impl Drop for TlsConn {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteSecurityContext(&self.ctx);
        }
    }
}

fn io_err(h: windows::core::HRESULT) -> std::io::Error {
    std::io::Error::other(windows::core::Error::from_hresult(h))
}

fn buf(ty: u32, p: *mut u8, n: usize) -> SecBuffer {
    SecBuffer { cbBuffer: n as u32, BufferType: ty, pvBuffer: p as _ }
}

fn desc(b: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc { ulVersion: SECBUFFER_VERSION, cBuffers: b.len() as u32, pBuffers: b.as_mut_ptr() }
}

/// Runs the server handshake on `tcp` (bounded by `deadline`).
pub fn accept(creds: &Creds, mut tcp: TcpStream, deadline: Duration) -> std::io::Result<TlsConn> {
    tcp.set_read_timeout(Some(deadline))?;
    let flags = ASC_REQ_SEQUENCE_DETECT | ASC_REQ_REPLAY_DETECT | ASC_REQ_CONFIDENTIALITY | ASC_REQ_EXTENDED_ERROR | ASC_REQ_ALLOCATE_MEMORY | ASC_REQ_STREAM;
    let mut ctx = SecHandle::default();
    let mut have_ctx = false;
    let mut inbuf: Vec<u8> = Vec::with_capacity(4096);
    let mut need_read = true;
    let started = std::time::Instant::now();
    let fail = |ctx: &SecHandle, have: bool, e: std::io::Error| {
        if have {
            unsafe {
                let _ = DeleteSecurityContext(ctx);
            }
        }
        Err(e)
    };
    loop {
        if need_read {
            if started.elapsed() > deadline || inbuf.len() > 64 * 1024 {
                return fail(&ctx, have_ctx, std::io::ErrorKind::TimedOut.into());
            }
            let mut chunk = [0u8; 4096];
            match tcp.read(&mut chunk) {
                Ok(0) => return fail(&ctx, have_ctx, std::io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => inbuf.extend_from_slice(&chunk[..n]),
                Err(e) => return fail(&ctx, have_ctx, e),
            }
        }
        let mut ib = [buf(SECBUFFER_TOKEN, inbuf.as_mut_ptr(), inbuf.len()), buf(SECBUFFER_EMPTY, std::ptr::null_mut(), 0)];
        let mut ob = [buf(SECBUFFER_TOKEN, std::ptr::null_mut(), 0)];
        let (ind, mut outd) = (desc(&mut ib), desc(&mut ob));
        let mut attrs = 0u32;
        let st = unsafe {
            AcceptSecurityContext(
                Some(&creds.h),
                if have_ctx { Some(&raw const ctx) } else { None },
                Some(&ind),
                flags,
                0,
                Some(&raw mut ctx),
                Some(&mut outd),
                &mut attrs,
                None,
            )
        };
        if st != SEC_E_INCOMPLETE_MESSAGE {
            have_ctx = have_ctx || st.is_ok();
        }
        if !ob[0].pvBuffer.is_null() {
            let out = unsafe { std::slice::from_raw_parts(ob[0].pvBuffer as *const u8, ob[0].cbBuffer as usize) };
            let w = tcp.write_all(out);
            unsafe {
                let _ = FreeContextBuffer(ob[0].pvBuffer);
            }
            if let Err(e) = w {
                return fail(&ctx, have_ctx, e);
            }
        }
        let extra = (ib[1].BufferType == SECBUFFER_EXTRA).then_some(ib[1].cbBuffer as usize);
        match st {
            SEC_E_OK => {
                let enc = extra.map(|n| inbuf[inbuf.len() - n..].to_vec()).unwrap_or_default();
                let mut sizes = SecPkgContext_StreamSizes::default();
                if let Err(e) = unsafe { QueryContextAttributesW(&ctx, SECPKG_ATTR_STREAM_SIZES, &mut sizes as *mut _ as _) } {
                    return fail(&ctx, true, std::io::Error::other(e));
                }
                return Ok(TlsConn { tcp, ctx, sizes, enc, plain: Vec::new(), pos: 0, eof: false });
            }
            SEC_I_CONTINUE_NEEDED => {
                match extra {
                    Some(n) => {
                        inbuf.drain(..inbuf.len() - n);
                        need_read = false;
                    }
                    None => {
                        inbuf.clear();
                        need_read = true;
                    }
                }
            }
            SEC_E_INCOMPLETE_MESSAGE => need_read = true,
            e => return fail(&ctx, have_ctx, io_err(e)),
        }
    }
}

impl TlsConn {
    /// Decrypts as many whole records from `enc` as possible into `plain`. Ok(false) = need more bytes.
    fn decrypt(&mut self) -> std::io::Result<bool> {
        let mut got = false;
        while !self.enc.is_empty() {
            let mut b = [
                buf(SECBUFFER_DATA, self.enc.as_mut_ptr(), self.enc.len()),
                buf(SECBUFFER_EMPTY, std::ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, std::ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, std::ptr::null_mut(), 0),
            ];
            let d = desc(&mut b);
            let st = unsafe { DecryptMessage(&self.ctx, &d, 0, None) };
            match st {
                SEC_E_OK => {
                    let mut extra = Vec::new();
                    for x in &b {
                        if x.BufferType == SECBUFFER_DATA && !x.pvBuffer.is_null() {
                            self.plain.extend_from_slice(unsafe { std::slice::from_raw_parts(x.pvBuffer as *const u8, x.cbBuffer as usize) });
                            got = true;
                        } else if x.BufferType == SECBUFFER_EXTRA && !x.pvBuffer.is_null() {
                            extra = unsafe { std::slice::from_raw_parts(x.pvBuffer as *const u8, x.cbBuffer as usize) }.to_vec();
                        }
                    }
                    self.enc = extra;
                }
                SEC_E_INCOMPLETE_MESSAGE => return Ok(got),
                SEC_I_CONTEXT_EXPIRED => {
                    self.eof = true;
                    self.enc.clear();
                    return Ok(true);
                }
                // Renegotiation (TLS 1.2) is not something a browser starts with a server; treat as an error.
                e => return Err(io_err(e)),
            }
        }
        Ok(got)
    }
}

impl Read for TlsConn {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.pos < self.plain.len() {
                let n = out.len().min(self.plain.len() - self.pos);
                out[..n].copy_from_slice(&self.plain[self.pos..self.pos + n]);
                self.pos += n;
                if self.pos == self.plain.len() {
                    self.plain.clear();
                    self.pos = 0;
                }
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            if self.decrypt()? {
                continue;
            }
            if self.enc.len() > 64 * 1024 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let mut chunk = [0u8; 16 * 1024 + 512];
            let n = self.tcp.read(&mut chunk)?;
            if n == 0 {
                return Ok(0);
            }
            self.enc.extend_from_slice(&chunk[..n]);
        }
    }
}

impl Write for TlsConn {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let (h, t, max) = (self.sizes.cbHeader as usize, self.sizes.cbTrailer as usize, self.sizes.cbMaximumMessage as usize);
        let n = data.len().min(max.max(1));
        let mut rec = vec![0u8; h + n + t];
        rec[h..h + n].copy_from_slice(&data[..n]);
        let p = rec.as_mut_ptr();
        let mut b = unsafe {
            [
                buf(SECBUFFER_STREAM_HEADER, p, h),
                buf(SECBUFFER_DATA, p.add(h), n),
                buf(SECBUFFER_STREAM_TRAILER, p.add(h + n), t),
                buf(SECBUFFER_EMPTY, std::ptr::null_mut(), 0),
            ]
        };
        let d = desc(&mut b);
        let st = unsafe { EncryptMessage(&self.ctx, 0, &d, 0) };
        if st.is_err() {
            return Err(io_err(st));
        }
        let total = (b[0].cbBuffer + b[1].cbBuffer + b[2].cbBuffer) as usize;
        self.tcp.write_all(&rec[..total])?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

impl crate::services::http::Conn for TlsConn {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        self.tcp.set_read_timeout(d)
    }
}

use std::ffi::c_void;
use std::path::PathBuf;

use explorer_tags_core::guids::{PKEY_EXPLORER_TAGS_PROJECT_TAG, PKEY_KEYWORDS};
use explorer_tags_core::{merge_tag_lists, parse_tag_list, read_file_tags_fast};
use windows::core::{implement, Interface, IUnknown, Result, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, S_FALSE, STG_E_ACCESSDENIED};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromStringVector, PropVariantToStringAlloc, PropVariantToStringVectorAlloc,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, IPropertyStoreCapabilities, IPropertyStoreCapabilities_Impl,
    IPropertyStoreFactory, IPropertyStoreFactory_Impl, IPropertyStore_Impl, GETPROPERTYSTOREFLAGS,
    GPS_READWRITE, PROPERTYKEY,
};

pub fn is_pkey_project_tag(key: &PROPERTYKEY) -> bool {
    key.fmtid == PKEY_EXPLORER_TAGS_PROJECT_TAG.fmtid
        && key.pid == PKEY_EXPLORER_TAGS_PROJECT_TAG.pid
}

pub fn is_pkey_keywords(key: &PROPERTYKEY) -> bool {
    key.fmtid == PKEY_KEYWORDS.fmtid && key.pid == PKEY_KEYWORDS.pid
}

pub fn build_string_vector_propvariant(tags: &[String]) -> Result<windows_core::PROPVARIANT> {
    let wides: Vec<Vec<u16>> = tags
        .iter()
        .map(|t| t.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    let ptrs: Vec<PCWSTR> = wides.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    unsafe { InitPropVariantFromStringVector(Some(&ptrs)) }
}

pub fn extract_propvariant_strings(pv: &windows_core::PROPVARIANT) -> Vec<String> {
    unsafe {
        let mut ppsz: *mut PWSTR = std::ptr::null_mut();
        let mut count: u32 = 0;
        if PropVariantToStringVectorAlloc(pv, &mut ppsz, &mut count).is_ok() && !ppsz.is_null() {
            let mut out = Vec::with_capacity(count as usize);
            let slice = std::slice::from_raw_parts(ppsz, count as usize);
            for &pw in slice {
                if !pw.is_null() {
                    if let Ok(s) = pw.to_string() {
                        for part in parse_tag_list(&s) {
                            if !out.contains(&part) {
                                out.push(part);
                            }
                        }
                    }
                    CoTaskMemFree(Some(pw.0 as *const c_void));
                }
            }
            CoTaskMemFree(Some(ppsz as *const c_void));
            return out;
        }

        if let Ok(pw) = PropVariantToStringAlloc(pv) {
            if !pw.is_null() {
                let out = pw
                    .to_string()
                    .map(|s| parse_tag_list(&s))
                    .unwrap_or_default();
                CoTaskMemFree(Some(pw.0 as *const c_void));
                return out;
            }
        }
    }
    Vec::new()
}

#[implement(IPropertyStore, IPropertyStoreCapabilities)]
pub struct TagOverlayPropertyStore {
    inner: Option<IPropertyStore>,
    path: PathBuf,
}

impl TagOverlayPropertyStore {
    pub fn new(inner: Option<IPropertyStore>, path: PathBuf) -> Self {
        crate::dll_add_ref();
        Self { inner, path }
    }

    fn inner_count(&self) -> u32 {
        self.inner
            .as_ref()
            .and_then(|ps| unsafe { ps.GetCount().ok() })
            .unwrap_or(0)
    }

    fn inner_contains_key(&self, target: &PROPERTYKEY) -> bool {
        let Some(ps) = &self.inner else {
            return false;
        };
        let count = unsafe { ps.GetCount().unwrap_or(0) };
        for i in 0..count {
            let mut k = PROPERTYKEY::default();
            if unsafe { ps.GetAt(i, &mut k) }.is_ok()
                && k.fmtid == target.fmtid
                && k.pid == target.pid
            {
                return true;
            }
        }
        false
    }

    fn extra_keys(&self) -> Vec<PROPERTYKEY> {
        if read_file_tags_fast(&self.path).is_empty() {
            return Vec::new();
        }
        let mut keys = Vec::with_capacity(2);
        if !self.inner_contains_key(&PKEY_EXPLORER_TAGS_PROJECT_TAG) {
            keys.push(PKEY_EXPLORER_TAGS_PROJECT_TAG);
        }
        if !self.inner_contains_key(&PKEY_KEYWORDS) {
            keys.push(PKEY_KEYWORDS);
        }
        keys
    }
}

impl Drop for TagOverlayPropertyStore {
    fn drop(&mut self) {
        crate::dll_release();
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IPropertyStore_Impl for TagOverlayPropertyStore_Impl {
    fn GetCount(&self) -> Result<u32> {
        let base = self.inner_count();
        let extra = self.extra_keys().len() as u32;
        Ok(base.saturating_add(extra))
    }

    fn GetAt(&self, iprop: u32, pkey: *mut PROPERTYKEY) -> Result<()> {
        if pkey.is_null() {
            return Err(E_POINTER.into());
        }
        let base = self.inner_count();
        if iprop < base {
            if let Some(ps) = &self.inner {
                let mut k = PROPERTYKEY::default();
                unsafe { ps.GetAt(iprop, &mut k)? };
                unsafe {
                    *pkey = k;
                }
                return Ok(());
            }
        }
        let extra = self.extra_keys();
        let idx = (iprop - base) as usize;
        let Some(k) = extra.get(idx) else {
            return Err(E_INVALIDARG.into());
        };
        unsafe {
            *pkey = *k;
        }
        Ok(())
    }

    fn GetValue(&self, key: *const PROPERTYKEY) -> Result<windows_core::PROPVARIANT> {
        if key.is_null() {
            return Err(E_POINTER.into());
        }
        let k = unsafe { &*key };

        if is_pkey_project_tag(k) {
            let tags = read_file_tags_fast(&self.path);
            if tags.is_empty() {
                return Ok(windows_core::PROPVARIANT::default());
            }
            return build_string_vector_propvariant(&tags);
        }

        if is_pkey_keywords(k) {
            let our_tags = read_file_tags_fast(&self.path);
            let native_pv = match &self.inner {
                Some(ps) => unsafe { ps.GetValue(key) }.unwrap_or_default(),
                None => windows_core::PROPVARIANT::default(),
            };
            if our_tags.is_empty() {
                return Ok(native_pv);
            }
            let native_tags = extract_propvariant_strings(&native_pv);
            let merged = merge_tag_lists(&native_tags, &our_tags);
            if merged.is_empty() {
                return Ok(windows_core::PROPVARIANT::default());
            }
            return build_string_vector_propvariant(&merged);
        }

        match &self.inner {
            Some(ps) => unsafe { ps.GetValue(key) },
            None => Ok(windows_core::PROPVARIANT::default()),
        }
    }

    fn SetValue(
        &self,
        key: *const PROPERTYKEY,
        propvar: *const windows_core::PROPVARIANT,
    ) -> Result<()> {
        if key.is_null() || propvar.is_null() {
            return Err(E_POINTER.into());
        }
        match &self.inner {
            Some(ps) => unsafe { ps.SetValue(key, &*propvar) },
            None => Err(STG_E_ACCESSDENIED.into()),
        }
    }

    fn Commit(&self) -> Result<()> {
        match &self.inner {
            Some(ps) => unsafe { ps.Commit() },
            None => Err(STG_E_ACCESSDENIED.into()),
        }
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IPropertyStoreCapabilities_Impl for TagOverlayPropertyStore_Impl {
    fn IsPropertyWritable(&self, key: *const PROPERTYKEY) -> Result<()> {
        if key.is_null() {
            return Err(E_POINTER.into());
        }
        let k = unsafe { &*key };
        if is_pkey_project_tag(k) {
            return Err(S_FALSE.into());
        }
        if let Some(ps) = &self.inner {
            if let Ok(caps) = ps.cast::<IPropertyStoreCapabilities>() {
                return unsafe { caps.IsPropertyWritable(key) };
            }
        }
        Err(S_FALSE.into())
    }
}

#[implement(IPropertyStoreFactory)]
pub struct TagOverlayPropertyStoreFactory {
    inner: IPropertyStoreFactory,
    path: PathBuf,
}

impl TagOverlayPropertyStoreFactory {
    pub fn new(inner: IPropertyStoreFactory, path: PathBuf) -> Self {
        crate::dll_add_ref();
        Self { inner, path }
    }

    fn wants_overlay_iid(riid: &GUID) -> bool {
        *riid == IPropertyStore::IID
            || *riid == IPropertyStoreCapabilities::IID
            || *riid == IUnknown::IID
    }
}

impl Drop for TagOverlayPropertyStoreFactory {
    fn drop(&mut self) {
        crate::dll_release();
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IPropertyStoreFactory_Impl for TagOverlayPropertyStoreFactory_Impl {
    fn GetPropertyStore(
        &self,
        flags: GETPROPERTYSTOREFLAGS,
        punkfactory: Option<&IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppv = std::ptr::null_mut();
        }
        let target_iid = unsafe { &*riid };
        if !TagOverlayPropertyStoreFactory::wants_overlay_iid(target_iid) {
            let unk: IUnknown = unsafe { self.inner.GetPropertyStore(flags, punkfactory)? };
            return unsafe { unk.query(target_iid, ppv).ok() };
        }

        let res: Result<IPropertyStore> =
            unsafe { self.inner.GetPropertyStore(flags, punkfactory) };

        match res {
            Ok(inner_ps) => {
                let overlay: IUnknown =
                    TagOverlayPropertyStore::new(Some(inner_ps), self.path.clone()).into();
                unsafe { overlay.query(target_iid, ppv).ok() }
            }
            Err(e) => {
                if (flags.0 & GPS_READWRITE.0) == 0 && !read_file_tags_fast(&self.path).is_empty() {
                    let overlay: IUnknown =
                        TagOverlayPropertyStore::new(None, self.path.clone()).into();
                    return unsafe { overlay.query(target_iid, ppv).ok() };
                }
                Err(e)
            }
        }
    }

    fn GetPropertyStoreForKeys(
        &self,
        rgkeys: *const PROPERTYKEY,
        ckeys: u32,
        flags: GETPROPERTYSTOREFLAGS,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppv = std::ptr::null_mut();
        }
        let target_iid = unsafe { &*riid };

        let wants_tag_key = if !rgkeys.is_null() && ckeys > 0 {
            let keys = unsafe { std::slice::from_raw_parts(rgkeys, ckeys as usize) };
            keys.iter()
                .any(|k| is_pkey_project_tag(k) || is_pkey_keywords(k))
        } else {
            false
        };

        if !wants_tag_key || !TagOverlayPropertyStoreFactory::wants_overlay_iid(target_iid) {
            let unk: IUnknown =
                unsafe { self.inner.GetPropertyStoreForKeys(rgkeys, ckeys, flags)? };
            return unsafe { unk.query(target_iid, ppv).ok() };
        }

        let res: Result<IPropertyStore> =
            unsafe { self.inner.GetPropertyStoreForKeys(rgkeys, ckeys, flags) };

        match res {
            Ok(inner_ps) => {
                let overlay: IUnknown =
                    TagOverlayPropertyStore::new(Some(inner_ps), self.path.clone()).into();
                unsafe { overlay.query(target_iid, ppv).ok() }
            }
            Err(e) => {
                if (flags.0 & GPS_READWRITE.0) == 0 {
                    let overlay: IUnknown =
                        TagOverlayPropertyStore::new(None, self.path.clone()).into();
                    return unsafe { overlay.query(target_iid, ppv).ok() };
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_tags_core::write_file_tags_ads;
    use std::fs;
    use tempfile::tempdir;
    use windows::Win32::UI::Shell::PropertiesSystem::PSCreateMemoryPropertyStore;

    const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
        pid: 2,
    };

    unsafe fn create_memory_store() -> IPropertyStore {
        let mut raw: *mut c_void = std::ptr::null_mut();
        PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw).unwrap();
        IPropertyStore::from_raw(raw)
    }

    #[test]
    fn test_overlay_reads_project_tag_from_ads_without_inner() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("doc.txt");
        fs::write(&file, b"content").unwrap();
        let tags = vec!["Важно".to_string(), "Релиз".to_string()];
        if write_file_tags_ads(&file, &tags).is_err() {
            return;
        }

        let store: IPropertyStore = TagOverlayPropertyStore::new(None, file).into();
        unsafe {
            let pv = store.GetValue(&PKEY_EXPLORER_TAGS_PROJECT_TAG).unwrap();
            assert_eq!(extract_propvariant_strings(&pv), tags);
            assert_eq!(store.GetCount().unwrap(), 2);
        }
    }

    #[test]
    fn test_overlay_merges_keywords_with_inner_without_duplicates() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("photo.jpg");
        fs::write(&file, b"jpg").unwrap();
        if write_file_tags_ads(&file, &["vacation".to_string(), "Отпуск".to_string()]).is_err() {
            return;
        }

        unsafe {
            let inner = create_memory_store();
            let native_pv =
                build_string_vector_propvariant(&["Nature".to_string(), "Vacation".to_string()])
                    .unwrap();
            inner.SetValue(&PKEY_KEYWORDS, &native_pv).unwrap();

            let overlay: IPropertyStore = TagOverlayPropertyStore::new(Some(inner), file).into();
            let merged_pv = overlay.GetValue(&PKEY_KEYWORDS).unwrap();
            assert_eq!(
                extract_propvariant_strings(&merged_pv),
                vec![
                    "Nature".to_string(),
                    "Vacation".to_string(),
                    "Отпуск".to_string()
                ]
            );
        }
    }

    #[test]
    fn test_overlay_passes_through_unrelated_properties_and_set_value() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("doc.docx");
        fs::write(&file, b"docx").unwrap();

        unsafe {
            let inner = create_memory_store();
            let title_pv = build_string_vector_propvariant(&["My Title".to_string()]).unwrap();
            let overlay: IPropertyStore = TagOverlayPropertyStore::new(Some(inner.clone()), file).into();
            overlay.SetValue(&PKEY_TITLE, &title_pv).unwrap();
            overlay.Commit().unwrap();

            let got = inner.GetValue(&PKEY_TITLE).unwrap();
            assert_eq!(extract_propvariant_strings(&got), vec!["My Title".to_string()]);

            let caps: IPropertyStoreCapabilities = overlay.cast().unwrap();
            assert!(caps.IsPropertyWritable(&PKEY_EXPLORER_TAGS_PROJECT_TAG).is_ok());
        }
    }

    #[test]
    fn test_overlay_preserves_native_keywords_when_file_has_no_explorer_tags() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("plain.jpg");
        fs::write(&file, b"jpg").unwrap();

        unsafe {
            let inner = create_memory_store();
            let native_pv = build_string_vector_propvariant(&["NativeOnly".to_string()]).unwrap();
            inner.SetValue(&PKEY_KEYWORDS, &native_pv).unwrap();

            let overlay: IPropertyStore = TagOverlayPropertyStore::new(Some(inner), file).into();
            let got = overlay.GetValue(&PKEY_KEYWORDS).unwrap();
            assert_eq!(extract_propvariant_strings(&got), vec!["NativeOnly".to_string()]);
        }
    }
}

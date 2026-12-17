// Enrollment only. This module is excluded from the appliance build.
const MANAGEMENT: &str = "envsiizraagpe-management.kms.eu-frankfurt-1.oraclecloud.com";
impl Session {
    fn metadata_get(
        &mut self,
        net: &mut impl Network,
        client: &Client,
        path: &str,
    ) -> Res<Z<Vec<u8>>> {
        let d = date(net.clock())?;
        let canonical = format!("date: {d}\n(request-target): get {path}\nhost: {MANAGEMENT}");
        let kid = Z::new(format!("ST{dollar}{}", self.token.as_str(), dollar = '$'));
        let auth = signature(
            &self.session,
            &mut self.rng,
            &kid,
            "date (request-target) host",
            &canonical,
        )?;
        let req = Z::new(format!(
            "GET {path} HTTP/1.1\r\nHost: {MANAGEMENT}\r\nDate: {d}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
            auth.as_str()
        ));
        client.exchange(&mut net.open(MANAGEMENT)?, MANAGEMENT, req.as_bytes())
    }
    pub fn public_pem(
        &mut self,
        net: &mut impl Network,
        client: &Client,
        slot: Slot,
    ) -> Res<String> {
        let path = format!("/20180608/keys/{}", slot.id());
        let reply = self.metadata_get(net, client, &path)?;
        if value(&reply, "/id")?.as_str() != slot.id()
            || value(&reply, "/protectionMode")?.as_str() != "HSM"
        {
            return Err(60);
        }
        let version = value(&reply, "/currentKeyVersion")?;
        if !version.starts_with("ocid1.keyversion.")
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return Err(61);
        }
        let reply = self.metadata_get(
            net,
            client,
            &format!("{path}/keyVersions/{}", version.as_str()),
        )?;
        if value(&reply, "/keyId")?.as_str() != slot.id() {
            return Err(62);
        }
        let pem = value(&reply, "/publicKey")?;
        if !pem.starts_with("-----BEGIN PUBLIC KEY-----") || pem.len() > 512 {
            return Err(63);
        }
        Ok(pem.as_str().into())
    }
}

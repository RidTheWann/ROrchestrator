// The settings page: files that fill in fields, and the test of a sign-on.
RO.on("[data-into]", (input) => input.addEventListener("change", async () => {
  input.form.elements[input.dataset.into].value = input.files[0] ? await input.files[0].text() : "";
}));

RO.on("form.sso", (form) => {
  "use strict";
  const { $, api, t } = RO;
  const note = $("[role=status]", form), value = (name) => form.elements[name].value.trim();
  const say = (text, ok) => { note.textContent = text; note.className = `text-sm ${ok ? "text-green-600 dark:text-green-400" : "text-red-500"}`; };
  // Only the fields of the chosen kind are sent.
  const sync = () => {
    for (const part of form.querySelectorAll("[data-kind]")) {
      part.hidden = part.dataset.kind !== value("ssoType");
      for (const field of part.querySelectorAll("[name]")) field.disabled = part.hidden;
    }
  };
  for (const radio of form.elements.ssoType) radio.addEventListener("change", sync);
  sync();

  $("[data-saml-metadata]", form).addEventListener("change", async (event) => {
    const file = event.target.files[0];
    if (!file) return;
    const xml = new DOMParser().parseFromString(await file.text(), "text/xml");
    const all = (name) => [...xml.getElementsByTagNameNS("*", name)];
    const places = all("SingleSignOnService").filter((n) => n.getAttribute("Location"));
    const place = places.find((n) => (n.getAttribute("Binding") || "").includes("HTTP-Redirect")) || places[0];
    const certificate = all("X509Certificate")[0]?.textContent.trim();
    if (xml.querySelector("parsererror") || !(place || certificate)) return say(t("Unable to parse valid SAML IdP metadata from XML file"));
    if (place) form.elements.samlEntryPoint.value = place.getAttribute("Location");
    if (certificate) form.elements.samlCert.value = certificate;
    say(t("IdP metadata imported. Check the fields and save."), true);
  });

  $("[data-sso-test]", form).addEventListener("click", async (event) => {
    const button = event.currentTarget, saml = value("ssoType") === "saml";
    button.disabled = true;
    say(t("Testing…"), true);
    try {
      const body = saml
        ? { samlEntryPoint: value("samlEntryPoint"), samlIssuer: value("samlIssuer"), samlCert: value("samlCert") }
        : { issuerUrl: value("oidcIssuerUrl"), clientId: value("oidcClientId"), scopes: value("oidcScopes") || "openid profile email" };
      // What is typed; without it the server takes the saved one.
      if (!saml && value("oidcClientSecret")) body.clientSecret = value("oidcClientSecret");
      const answer = await api(`/api/auth/${saml ? "saml" : "oidc"}/test`, { method: "POST", body });
      if (!answer.ok) throw new Error(answer.error || t("Connection test failed"));
      say(answer.message || `${t("Connection OK.")} ${answer.issuerUrl || ""}`, true);
    } catch (e) {
      say(e.message);
    }
    button.disabled = false;
  });
});

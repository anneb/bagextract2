# bagextract2 — BAG 2.0 extract naar GeoPackage (Rust)

Converteert het Kadaster BAG 2.0 extract (XML) in één stap naar een GeoPackage.
Geïnspireerd op [bagextract](../bagextract) (Node.js, XML → PostGIS SQL), maar:

* één binary, geen Node/PostgreSQL nodig;
* output is direct een `.gpkg` (inclusief ruimtelijke R-tree indexen en attribuut-indexen),
  te openen in QGIS, GDAL/ogr2ogr, DuckDB spatial, enz.;
* parsen gebeurt parallel over alle cores: elk XML-deelbestand in de zips is één taak,
  iedere thread leest zelf uit de zip (eigen file handle), en één writer-thread
  schrijft alles in één SQLite-transactie weg.

## Bouwen

```bash
cargo build --release
```

Windows-build (cross-compile vanuit Linux/WSL, levert één losse `.exe` zonder DLL's):

```bash
rustup target add x86_64-pc-windows-gnu
cargo install cargo-zigbuild
pip install ziglang            # C-compiler voor SQLite en ring
cargo zigbuild --release --target x86_64-pc-windows-gnu
# -> target/x86_64-pc-windows-gnu/release/bagextract2.exe
```

Op Windows zelf kan ook gewoon `cargo build --release` (met de MSVC-toolchain).

## Gebruik

```bash
# extract automatisch downloaden (naar ./intermediate) en converteren
./target/release/bagextract2 --download -o bag.gpkg

# zelf gedownload lvbag-extract-nl.zip: de binnenste zips worden uitgepakt naar ./intermediate
./target/release/bagextract2 lvbag-extract-nl.zip -o bag.gpkg

# of een map waarin de binnenste zips (9999PND08112026.zip, ...) al staan
./target/release/bagextract2 /pad/naar/intermediate -o bag.gpkg

# complete kopie van de BAG (alle historie, alle statussen) + views *_actueel
./target/release/bagextract2 --download --compleet -o bag_compleet.gpkg
```

`--download` slaat de download over als `lvbag-extract-nl.zip` in de workdir al even groot is als het bestand bij PDOK.

| optie | betekenis |
|---|---|
| `-o, --output` | output GeoPackage (standaard `bag.gpkg`) |
| `-f, --force` | bestaande output overschrijven |
| `--download` | download het actuele extract van PDOK (in plaats van een invoerpad) |
| `--url` | andere download-URL |
| `--compleet` | complete kopie: alle voorkomens en statussen, plus views `<tabel>_actueel` |
| `--historie` | alleen: alle voorkomens (historie) opnemen |
| `--niet-bestaand` | alleen: ook gesloopte / ingetrokken / niet gerealiseerde / ten onrechte opgevoerde objecten |
| `--peildatum YYYY-MM-DD` | datum voor "actueel" (standaard: datum van het extract) |
| `--geen-adres` | geen tabel `adres` aanmaken |
| `--geen-gemeentenamen` | gemeentenamen niet bij PDOK ophalen (tabel `gemeente` bevat dan alleen codes) |
| `--alleen pnd,vbo,...` | alleen bepaalde objecttypen (`pnd,vbo,num,opr,wpl,lig,sta,gwr`) |
| `-j, --threads N` | aantal parser-threads (standaard: alle cores) |
| `--workdir DIR` | map voor download en uitgepakte zips (standaard `./intermediate`) |

## Twee varianten

**Standaard (actueel):** alleen voorkomens die op de peildatum geldig zijn
(`begin <= peildatum < eind`), en alleen objecten die bestaan of nog gebouwd gaan
worden. Kleiner (±12 GB) en direct bruikbaar.

**`--compleet`:** de hele BAG, alle voorkomens en alle statussen. Daarnaast zijn er
views `pand_actueel`, `verblijfsobject_actueel`, `nummeraanduiding_actueel` enz. met
precies dezelfde selectie als de standaardvariant. In QGIS/GDAL zijn deze views net zo
snel als tabellen: GDAL gebruikt automatisch de ruimtelijke index van de onderliggende tabel.

Een *view* in een GeoPackage is een opgeslagen query (SQLite `CREATE VIEW`) die in
`gpkg_contents` als laag is aangemeld. Er staat geen extra data in; het filter wordt
bij het lezen toegepast.

### Welke statussen tellen als "bestaand of te bouwen"?

| object | wél opgenomen | niet opgenomen |
|---|---|---|
| pand | Bouwvergunning verleend, Bouw gestart, Pand in gebruik (niet ingemeten), Pand in gebruik, Verbouwing pand, Pand buiten gebruik, Sloopvergunning verleend | Niet gerealiseerd pand, Pand gesloopt, Pand ten onrechte opgevoerd |
| verblijfsobject | Verblijfsobject gevormd, Verblijfsobject in gebruik (niet ingemeten), Verblijfsobject in gebruik, Verbouwing verblijfsobject, Verblijfsobject buiten gebruik | Niet gerealiseerd verblijfsobject, Verblijfsobject ingetrokken, Verblijfsobject ten onrechte opgevoerd |
| nummeraanduiding, openbare ruimte | Naamgeving uitgegeven | Naamgeving ingetrokken |
| woonplaats | Woonplaats aangewezen | Woonplaats ingetrokken |
| ligplaats, standplaats | Plaats aangewezen | Plaats ingetrokken |
| gemeente-woonplaats | definitief | voorlopig |

De lijsten staan in `Kind::niet_bestaand_status()` in `src/parse.rs`.

Deze selectie is gelijk aan wat Kadaster een **huidig** voorkomen noemt: een *actueel*
voorkomen (actief en geldig op de peildatum) zonder eindstatus. De statuslijsten hierboven
zijn identiek aan die in de [Praktijkhandleiding BAG](https://imbag.github.io/praktijkhandleiding/artikelen/welke-populatie-van-objecten-wordt-geselecteerd-in-de-berekeningen-in-het-Kwaliteitsdashboard).

Geldigheid: `beginGeldigheid <= peildatum` en (`eindGeldigheid` leeg of `> peildatum`).
De einddatum telt dus niet mee. Bij meerdere mutaties op één dag krijgen de tussenliggende
voorkomens begin = eind en zijn ze nooit geldig; alleen het laatste voorkomen van die dag telt.
Inactieve en niet-BAG-voorkomens staan niet in de gewone objectbestanden, maar in de aparte zips
`9999Inactief…` en `9999NietBag…`, die bagextract2 niet inleest
([Geoforum, antwoord Kadaster](https://geoforum.nl/t/lv-bag-extract-inactief-nietbag-en-inonderzoek-zip-bestanden/5661)).

## Tabellen en views

Elke BAG-tabel bestaat twee keer:

* **`<naam>_t`**: de tabel met de data. Statussen en typen staan erin als kleine getallen (codes).
* **`<naam>`**: een view op `<naam>_t` die de codes vervangt door de tekst, met de kolomnamen
  van het oude PostGIS-schema van bagextract.

Voor normaal gebruik (QGIS, `ogr2ogr`, SQL) gebruik je de views. Een ruimtelijke selectie op een
view is net zo snel als op de tabel, omdat GDAL de R-tree van `<naam>_t` gebruikt. Bij een volledige
doorloop van een grote tabel (tellen, groeperen, exporteren) is de view 15–50% trager dan
`<naam>_t`, door het opzoeken van de tekst per rij. Wie dat merkt, kan rechtstreeks `<naam>_t`
met de codes gebruiken.

| view (tabel = view + `_t`) | geometrie | inhoud |
|---|---|---|
| `adres` | POINT `geopunt` | alle actuele hoofd- én nevenadressen van bestaande/te bouwen verblijfsobjecten, ligplaatsen en standplaatsen: straat, huisnummer, huisletter, toevoeging, postcode, woonplaats, gemeentecode, **gemeentenaam, provincie**, gebruiksdoel, oppervlakte, pand-id, status. Bij lig-/standplaatsen is het punt het zwaartepunt van het vlak |
| `pand` | POLYGON `geovlak` | panden, bouwjaar, status |
| `verblijfsobject` | POINT `geopunt` | hoofdadres, status, oppervlakte, `gebruiksdoel` en `pandidentificatie` (komma-gescheiden tekst). Heeft een VBO alleen een vlak, dan is het punt het zwaartepunt daarvan |
| `verblijfsobjectgebruiksdoel` | – | één rij per gebruiksdoel: `identificatie`, begin/eind, `verblijfsobjectstatus`, `gebruiksdoelverblijfsobject` (zoals vroeger), plus `verblijfsobjectfid` |
| `verblijfsobjectpand` | – | één rij per gerelateerd pand: `identificatie`, begin/eind, `verblijfsobjectstatus`, `gerelateerdpand` (zoals vroeger), plus `verblijfsobjectfid` |
| `adresseerbaarobjectnevenadres` | – | `identificatie`, `nevenadres`, `typeadresseerbaarobject`, `objectfid` |
| `nummeraanduiding` | – | postcode, huisnummer, huisletter, toevoeging, status, type, openbare ruimte, woonplaats |
| `openbareruimte` | – | straatnamen, status, type |
| `woonplaats` | MULTIPOLYGON `geovlak` | woonplaatsen |
| `ligplaats`, `standplaats` | POLYGON `geovlak` | met hoofdadres en status |
| `gemeente_woonplaats` | – | relatie woonplaats ↔ gemeente |

In de `--compleet`-variant is er per view ook een `<naam>_actueel` (alleen actueel en bestaand of te bouwen).

Hulptabellen (geen view, worden door de views gebruikt):

| tabel | inhoud |
|---|---|
| `gemeente` | `gemeentecode`, `gemeentenaam`, `provinciecode`, `provincienaam`. De codes komen uit de BAG (`gemeente_woonplaats`), de namen en provincies uit [PDOK Bestuurlijke Gebieden](https://api.pdok.nl/kadaster/bestuurlijkegebieden/ogc/v1) (Kadaster). Die worden tijdens de conversie opgehaald; met `--geen-gemeentenamen` of zonder internet blijven de namen leeg. PDOK levert alleen de huidige gemeenten, dus in de `--compleet`-variant hebben opgeheven gemeenten geen naam |
| `straatnaam` | elke straatnaamtekst één keer (`fid`, `naam`). "Kerkstraat" staat er dus één keer in, ook al zijn er honderden |
| `domein_<naam>` | codes en teksten van statussen en typen, zie hieronder |

`adres_t` verwijst met `straatnaamfid` / `verkortestraatnaamfid` naar `straatnaam`, met
`woonplaatsfid` naar `woonplaats_t` en met `gemeentefid` naar `gemeente`. De view `adres` zet daar
weer de teksten voor in de plaats.

`adres_t` is een echte tabel en geen view over de andere tabellen. Een view met vier joins over
10 miljoen rijen is te traag om in QGIS te verkennen, en zo heeft `adres` een eigen ruimtelijke index.
Ook in de `--compleet`-variant bevat `adres` alleen de actuele selectie.

In de `_t`-tabellen verwijzen de koppeltabellen met `verblijfsobjectfid` / `objectfid` naar de
`fid` van het voorkomen. Dat werkt ook in de `--compleet`-variant, waar één identificatie meerdere voorkomens heeft.

Alle geometrieën zijn 2D in EPSG:28992 (RD New). Datums zijn GeoPackage `DATE` (`YYYY-MM-DD`).
Polygonen hebben geen bounding box in de geometrie-header (optioneel in de standaard, scheelt 32 bytes per pand).
In de `_t`-tabellen staat de geometriekolom achteraan, zodat het opzoeken van bijvoorbeeld een
woonplaatsnaam niet eerst langs een grote geometrie hoeft.

Voorbeeld:

```sql
SELECT openbareruimtenaam, huisnummer, huisletter, huisnummertoevoeging, postcode,
       woonplaatsnaam, gemeentenaam, provincienaam, gebruiksdoel, oppervlakte, adresseerbaarobjectstatus
FROM adres WHERE postcode = '6131BE' ORDER BY huisnummer;
```

### Codes

Codes en hun tekst staan in kleine opzoektabellen `domein_<naam>` (`code`, `waarde`), bijvoorbeeld
`domein_pandstatus` en `domein_gebruiksdoel`. Daarnaast staan ze in de GeoPackage schema-extensie
(`gpkg_data_columns` + `gpkg_data_column_constraints`). GDAL leest dat als *field domain*, zodat
QGIS ook in een `_t`-tabel de tekst toont.

Snel filteren op code in een `_t`-tabel:

```sql
SELECT p.* FROM pand_t p
JOIN domein_pandstatus d ON d.code = p.pandstatus
WHERE d.waarde = 'Pand in gebruik';
```

In `adres_t.adresseerbaarobjectstatus` zijn ligplaatscodes +100 en standplaatscodes +200, zodat
één kolom alle drie de objecttypen bevat (`domein_adresseerbaarobjectstatus`).

## Verschillen met bagextract (PostGIS)

De views hebben dezelfde namen en kolommen als de tabellen van het oude PostGIS-schema van
bagextract. Bestaande SQL werkt dus grotendeels zonder aanpassing, ook voor de koppeltabellen
`verblijfsobjectgebruiksdoel` en `verblijfsobjectpand`. Verschillen:

| oud (PostGIS) | nieuw (GeoPackage) |
|---|---|
| kolom `id` | `fid` |
| `verblijfsobject.geovlak` | vervallen; `geopunt` is het zwaartepunt als er geen punt is |
| `adresseerbaarobjectnevenadres` had alleen `identificatie`, `nevenadres` | die kolommen bestaan nog; `typeadresseerbaarobject` en `objectfid` zijn erbij |
| views `pandactueel`, `pandactueelbestaand`, … | standaardvariant: de views zelf zijn al actueel en bestaand; `--compleet`: `pand_actueel`, … |
| `postprocess.sql` (indexen, views) | niet nodig, zit al in de GeoPackage |
| geen `adres`-tabel | view `adres` |

## Opbouw

* `src/parse.rs` — streaming XML parser (quick-xml), één record per BAG-voorkomen, filter op peildatum/status
* `src/geom.rs` — GML posList → GeoPackage geometry blob (WKB), zwaartepunt
* `src/gpkg.rs` — GeoPackage schema, inserts, R-tree + triggers (`ST_MinX` e.d. worden als SQLite-functies geregistreerd), views, tabel `adres`
* `src/main.rs` — CLI, download, zips zoeken/uitpakken, rayon thread pool, writer

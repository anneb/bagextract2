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

## Tabellen

| tabel | geometrie | inhoud |
|---|---|---|
| `adres` | POINT `geopunt` | alle actuele hoofd- én nevenadressen van bestaande/te bouwen verblijfsobjecten, ligplaatsen en standplaatsen: straat, huisnummer, huisletter, toevoeging, postcode, woonplaats, gemeentecode, gebruiksdoel, oppervlakte, pand-id. Bij lig-/standplaatsen is het punt het zwaartepunt van het vlak |
| `pand` | POLYGON `geovlak` | panden, bouwjaar, status |
| `verblijfsobject` | POINT `geopunt` | hoofdadres, status, oppervlakte, `gebruiksdoel` en `pandidentificatie` (komma-gescheiden tekst). Heeft een VBO alleen een vlak, dan is het punt het zwaartepunt daarvan |
| `verblijfsobjectgebruiksdoel` | – | `verblijfsobjectfid`, `gebruiksdoel` (code): één rij per gebruiksdoel |
| `verblijfsobjectpand` | – | `verblijfsobjectfid`, `gerelateerdpand`: één rij per gerelateerd pand |
| `adresseerbaarobjectnevenadres` | – | `typeadresseerbaarobject` (code), `objectfid`, `identificatie`, `nevenadres` |
| `nummeraanduiding` | – | postcode, huisnummer, huisletter, toevoeging, openbare ruimte, woonplaats |
| `openbareruimte` | – | straatnamen e.d. |
| `woonplaats` | MULTIPOLYGON `geovlak` | woonplaatsen |
| `ligplaats`, `standplaats` | POLYGON `geovlak` | met hoofdadres |
| `gemeente_woonplaats` | – | relatie woonplaats ↔ gemeente |

`adres` is een echte tabel en geen view. Een view met vier joins over 10 miljoen
rijen is te traag om in QGIS te verkennen, en zo krijgt `adres` een eigen ruimtelijke index.
Ook in de `--compleet`-variant bevat `adres` alleen de actuele selectie.

Koppeltabellen verwijzen met `verblijfsobjectfid` / `objectfid` naar de `fid` van het
voorkomen. Dat werkt ook in de `--compleet`-variant, waar één identificatie meerdere voorkomens heeft:

```sql
SELECT v.identificatie, p.gerelateerdpand
FROM verblijfsobject v JOIN verblijfsobjectpand p ON p.verblijfsobjectfid = v.fid;
```

### Codes en field domains

Statussen, `openbareruimtetype`, `typeadresseerbaarobject` en `gebruiksdoel` (in de
koppeltabel) zijn opgeslagen als kleine getallen. Dat scheelt ongeveer 2 GB herhaalde
tekst. De betekenis staat in de GeoPackage schema-extensie (`gpkg_data_columns` +
`gpkg_data_column_constraints`). GDAL leest dat als *field domain*, en QGIS toont
daardoor de tekst in plaats van het getal.

In SQL vertaal je een code zo:

```sql
SELECT p.identificatie, c.description AS pandstatus
FROM pand p
JOIN gpkg_data_column_constraints c
  ON c.constraint_name = 'pandstatus' AND c.value = p.pandstatus;
```

Zie `SELECT * FROM gpkg_data_column_constraints` voor alle codes. In `adres.adresseerbaarobjectstatus`
zijn ligplaatscodes +100 en standplaatscodes +200, zodat één kolom alle drie de typen bevat
(domein `adresseerbaarobjectstatus`).

Alle geometrieën zijn 2D in EPSG:28992 (RD New). Datums zijn GeoPackage `DATE` (`YYYY-MM-DD`).
Polygonen hebben geen bounding box in de geometrie-header (optioneel in de standaard, scheelt 32 bytes per pand).

Voorbeeld:

```sql
SELECT openbareruimtenaam, huisnummer, huisletter, huisnummertoevoeging, postcode,
       woonplaatsnaam, gebruiksdoel, oppervlakte
FROM adres WHERE postcode = '6131BE' ORDER BY huisnummer;
```

## Verschillen met bagextract (PostGIS): bestaande SQL aanpassen

De tabel- en kolomnamen volgen het oude PostGIS-schema van bagextract. Een aantal velden is
nu als code opgeslagen of naar een koppeltabel verplaatst. Queries die daarop leunen moet je aanpassen.

| oud (PostGIS) | nieuw (GeoPackage) | aanpassing |
|---|---|---|
| `pand.pandstatus` = tekst (enum) | `pand.pandstatus` = code | via `gpkg_data_column_constraints`, zie hieronder |
| `verblijfsobject.verblijfsobjectstatus`, `nummeraanduiding.nummeraanduidingstatus`, `openbareruimte.openbareruimtestatus`, `woonplaats.woonplaatsstatus`, `ligplaats.ligplaatsstatus`, `standplaats.standplaatsstatus`, `gemeente_woonplaats.status` = tekst | code | idem |
| `nummeraanduiding.typeadresseerbaarobject`, `openbareruimte.openbareruimtetype` = tekst | code | idem |
| `verblijfsobjectgebruiksdoel (identificatie, begindatum…, einddatum…, verblijfsobjectstatus, gebruiksdoelverblijfsobject)` | `verblijfsobjectgebruiksdoel (verblijfsobjectfid, gebruiksdoel)`, gebruiksdoel als code | join op `verblijfsobject.fid`; of gebruik de tekstkolom `verblijfsobject.gebruiksdoel` |
| `verblijfsobjectpand (identificatie, begindatum…, einddatum…, verblijfsobjectstatus, gerelateerdpand)` | `verblijfsobjectpand (verblijfsobjectfid, gerelateerdpand)` | join op `verblijfsobject.fid`; of gebruik `verblijfsobject.pandidentificatie` |
| `adresseerbaarobjectnevenadres (identificatie, nevenadres)` | `adresseerbaarobjectnevenadres (typeadresseerbaarobject, objectfid, identificatie, nevenadres)` | `identificatie` en `nevenadres` werken zoals vroeger |
| `verblijfsobject.geovlak` | vervallen; `geopunt` is het zwaartepunt als er geen punt is | – |
| views `pandactueel`, `pandactueelbestaand`, … | standaardvariant: de tabellen zelf zijn al actueel en bestaand; `--compleet`: views `pand_actueel`, … | viewnaam aanpassen |
| `postprocess.sql` (indexen, views) | niet nodig, zit al in de GeoPackage | – |

Statusfilter, oud:

```sql
SELECT * FROM pand WHERE pandstatus = 'Pand in gebruik';
```

nieuw:

```sql
SELECT p.* FROM pand p
JOIN gpkg_data_column_constraints c
  ON c.constraint_name = 'pandstatus' AND c.value = p.pandstatus
WHERE c.description = 'Pand in gebruik';
```

Gebruiksdoel, oud:

```sql
SELECT v.* FROM verblijfsobject v
JOIN verblijfsobjectgebruiksdoel g ON g.identificatie = v.identificatie
WHERE g.gebruiksdoelverblijfsobject = 'winkelfunctie';
```

nieuw:

```sql
SELECT v.* FROM verblijfsobject v
JOIN verblijfsobjectgebruiksdoel g ON g.verblijfsobjectfid = v.fid
JOIN gpkg_data_column_constraints c
  ON c.constraint_name = 'gebruiksdoel' AND c.value = g.gebruiksdoel
WHERE c.description = 'winkelfunctie';
```

of, eenvoudiger maar zonder index:

```sql
SELECT * FROM verblijfsobject WHERE ',' || gebruiksdoel || ',' LIKE '%,winkelfunctie,%';
```

In QGIS hoef je niets aan te passen: de codes worden via de field domains als tekst getoond.
De tabel `adres` bevat de status als code (`adresseerbaarobjectstatus`); de straat, woonplaats
en `gebruiksdoel` zijn daar gewoon tekst.

## Opbouw

* `src/parse.rs` — streaming XML parser (quick-xml), één record per BAG-voorkomen, filter op peildatum/status
* `src/geom.rs` — GML posList → GeoPackage geometry blob (WKB), zwaartepunt
* `src/gpkg.rs` — GeoPackage schema, inserts, R-tree + triggers (`ST_MinX` e.d. worden als SQLite-functies geregistreerd), views, tabel `adres`
* `src/main.rs` — CLI, download, zips zoeken/uitpakken, rayon thread pool, writer

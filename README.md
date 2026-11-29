# cwvista

**cwvista** è un programma da terminale per **Linux**, scritto in **Rust**
(edizione 2021) e derivato da cWizard. Decodifica audio Morse CW in tempo reale e consente di
trasmettere testo in Morse, tramite audio o tramite una radio controllata con
Hamlib. Opzionalmente riconosce i nominativi e usa Ollama locale per correggere
il testo ricevuto.

## Requisiti

- **Sistema operativo:** Linux, con terminale che supporti Unicode e colori ANSI.
- **Compilazione:** toolchain Rust e Cargo. Cargo scarica le dipendenze Rust
  elencate in `Cargo.toml`.
- **Audio:** `arecord` per acquisire audio e `aplay` per trasmettere il tono
  audio; entrambi sono forniti dal pacchetto `alsa-utils`. `arecord` non serve
  con `--stdin`; `aplay` non serve per il TX via Hamlib.
- **Nominativi, facoltativo:** `curl` e connessione Internet almeno al primo
  utilizzo di `--callsigns`, per scaricare il database CTY.
- **Ollama, facoltativo:** server [Ollama](https://ollama.com/) locale avviato,
  modello installato e file del prompt accessibile. L'audio non viene inviato
  a Ollama: il programma gli invia il testo decodificato.
- **Hamlib, facoltativo:** [Hamlib](https://hamlib.github.io/) con `rigctld`
  avviato separatamente e collegato alla radio; la radio e il backend devono
  supportare le operazioni richieste. `rigctl` è utile per elencare i modelli.

Per esempio, su Debian/Ubuntu, installare gli strumenti audio e `curl` con:

```console
sudo apt install alsa-utils curl
```

## Compilazione e avvio

Eseguire dalla directory del progetto:

```console
cargo build --release
```

Avviare la ricezione con il tono CW a 600 Hz:

```console
./target/release/cwvista --frequency 600 --status
```

Il dispositivo ALSA predefinito deve essere configurato per acquisire il
microfono o l'ingresso audio desiderato. Per elencare i dispositivi:

```console
arecord -L
```

Per sceglierne uno usare `--device NOME`. Il testo va su stdout;
`--status` mostra la barra del livello e i WPM stimati sopra il testo continuo
quando stdout e stderr condividono il terminale. La schermata mostra la parte
più recente del testo e va a capo dopo due secondi di silenzio audio. Il ritorno
a capo è solo visivo e non viene aggiunto all'output reindirizzato. Per
conservare integralmente il testo, reindirizzare stdout su
un file: in questo caso lo stato viene scritto separatamente su stderr.
Ctrl-C arresta la cattura. `--help` elenca tutte le opzioni.

## Opzioni

| Opzione | Uso | Default |
| --- | --- | --- |
| `-h`, `--help` | Mostra l'aiuto ed esce | |
| `--device NOME` | Dispositivo ALSA usato da `arecord` | `default` |
| `--output-device NOME` | Dispositivo ALSA usato da `aplay` per trasmettere | `default` |
| `--stdin` | Legge PCM grezzo da stdin invece di usare `arecord` | disattivato |
| `--rate HZ` | Frequenza di campionamento, da 8000 a 192000 Hz | `8000` |
| `--frequency HZ` | Frequenza del tono, da 100 Hz a un quarto di `--rate` | `600` |
| `--threshold N` | Soglia minima normalizzata, da 0.0001 a 1 | `0.01` |
| `--wpm N` | Stima iniziale della velocità, da 5 a 60 WPM | `20` |
| `--rigctld IP:PORTA` | Abilita radio Hamlib tramite server rigctld; IP numerico e porta | disattivato |
| `--status` | Mostra frequenza, filtro, livello e WPM | disattivato |
| `--callsigns` | Evidenzia nominativi plausibili e mostra dati DXCC | disattivato |
| `--mycallsign CALL` | Mostra il proprio nominativo e lo esclude dalla lista CTY; non abilita `--callsigns` | non impostato |
| `--ollama` | Abilita la correzione locale | disattivato |
| `--ollama-model NOME` | Modello Ollama installato | `qwen2.5:0.5b` |
| `--ollama-port N` | Porta locale Ollama, da 1 a 65535 | `11434` |
| `--ollama-prompt FILE` | File del prompt di sistema | `./ollama-prompt.md` |
| `--ollama-debug FILE` | Aggiunge richieste e risposte al log; richiede `--ollama` | disattivato |

Le opzioni `--ollama-model`, `--ollama-port` e `--ollama-prompt` configurano
Ollama, ma non lo attivano: occorre anche `--ollama`. Il nominativo impostato
con `--mycallsign` va specificato a ogni avvio.

## Esempi di utilizzo

Tutti i comandi seguenti si eseguono dalla directory del progetto; sostituire
i dispositivi, il nominativo e gli indirizzi di esempio con quelli effettivi.
Ogni blocco è indipendente, salvo dove indicato.

Mostrare l'aiuto:

```console
./target/release/cwvista --help
```

Ricevere e visualizzare lo stato:

```console
./target/release/cwvista --status
```

Riconoscere i nominativi ricevuti, escludendo il proprio dalla lista:

```console
./target/release/cwvista --status --callsigns --mycallsign IZ1ABC
```

Selezionare ingresso, tono, soglia e velocità iniziale:

```console
./target/release/cwvista --device hw:1,0 --frequency 700 --threshold 0.02 --wpm 25 --status
```

Selezionare separatamente ingresso e uscita audio:

```console
./target/release/cwvista --device hw:1,0 --output-device hw:2,0 --status
```

Usare una frequenza di campionamento diversa:

```console
./target/release/cwvista --rate 48000 --frequency 700 --status
```

Leggere PCM grezzo da stdin e salvare il testo decodificato:

```console
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin --rate 8000 --status > ricevuto.txt
```

Usare Ollama già avviato, con un modello installato e log diagnostico:

```console
./target/release/cwvista --status --ollama --ollama-model qwen3:8b --ollama-port 11434 --ollama-prompt ./ollama-prompt.md --ollama-debug ollama-debug.log
```

L'uso con Hamlib e la preparazione di Ollama sono descritti nelle rispettive
sezioni seguenti.

## Riconoscimento dei nominativi

Con `--callsigns` occorrono `curl` e una connessione Internet almeno al primo
utilizzo. Un thread separato scarica il database pubblico
[CTY di country-files.com](https://www.country-files.com/cty/cty_wt_mod.dat)
e lo salva in `${XDG_CACHE_HOME:-$HOME/.cache}/cwcli/cty_wt_mod.dat`.
Il nome `cwcli` della cache è mantenuto per compatibilità con la versione precedente.
La cache viene controllata ogni giorno e aggiornata quando ha almeno sette
giorni; se il download fallisce, viene mantenuta la cache valida precedente e
la schermata segnala l'errore (`CTY!` se usa la cache). Il download non
blocca la decodifica.

Su un terminale condiviso da stdout e stderr, tre righe sotto lo stato mostrano
i tre nominativi distinti più recenti, con il più recente in basso, con entità DXCC,
continente, zone CQ e ITU, coordinate e scostamento UTC indicativi. Una riga
separa i nominativi dal testo RX/TX. Nei terminali molto piccoli lo spazio dei
nominativi si riduce e il separatore viene omesso se necessario, per conservare
una riga di testo. Le coordinate usano longitudine
positiva verso est. Si tratta dei dati associati al prefisso, non
necessariamente della posizione effettiva della stazione; UTC non considera
automaticamente l'ora legale. I prefissi portatili e le eccezioni esatte CTY
vengono riconosciuti; `/MM` e `/AM` non vengono attribuiti a una nazione.
Una nuova occorrenza di un nominativo già visto lo riporta nella riga in basso.
Nelle righe CTY i nominativi sono evidenziati in verde e i dettagli restano
chiari; eventuali errori CTY sono evidenziati in rosso.
La lista contiene solo i nominativi ricevuti, non quelli trasmessi.
Con `--mycallsign` si indica il proprio nominativo base: viene escluso dal
riconoscimento CTY, anche con prefissi o suffissi portatili separati da `/`,
ma rimane nel testo ricevuto o trasmesso e appare nella barra di stato.
L'opzione non attiva `--callsigns`.

Un nominativo completo e plausibile con prefisso noto appare verde; l'ultima
parola viene considerata completa dopo due secondi di inattività o a fine
input. Con Ollama rimane gialla finché è in attesa, poi diventa verde se
riconosciuta, anche se corretta. Il controllo verifica forma e prefisso:
**non dimostra che il nominativo sia assegnato o attivo** e può produrre falsi
positivi. Senza terminale condiviso il riconoscimento viene disattivato con
un avviso su stderr e stdout resta testo semplice.

## Interfaccia e decodifica

La barra nello stato rappresenta il livello del tono selezionato su scala
logaritmica da -60 a 0 dB rispetto all'ampiezza normalizzata. Il simbolo `┃`
magenta mantiene visibile il picco per due secondi, sullo stesso sfondo grigio
uniforme della barra. La barra è disponibile sul terminale condiviso e scende
gradualmente a 30 dB al secondo, mentre risponde subito agli aumenti. Il
decadimento riguarda solo la visualizzazione, non la decodifica;
lo stato reindirizzato rimane testuale. Sui terminali più
ampi la riga di stato evidenzia frequenza, filtro e WPM, e colora la barra
dal verde al giallo e al rosso; sui terminali stretti usa una versione compatta.
Quando c'è spazio, sotto lo stato il grafico compatto `AUDIO` mostra rettangoli
affiancati per il livello medio del tono nel tempo, con campioni di circa 100 ms
e fino a 6,4 secondi di storia. Il livello corrente e il picco sono mostrati
prima dello storico. La scala è logaritmica come la barra; gli intervalli tra
campioni vengono interpolati e non mostrano quindi l'andamento reale durante
eventuali interruzioni. Nei terminali piccoli il grafico viene nascosto.
Il punto accanto a `AUDIO` è verde quando il decoder rileva un tono CW
durante l'ultimo aggiornamento, rosso in trasmissione e grigio altrimenti.
Quando Ollama è abilitato, il punto accanto a `AI` è verde durante una
richiesta, rosso in caso di errore o risposta non valida e grigio a riposo.

La frequenza iniziale è 600 Hz, la frequenza di campionamento è 8000 Hz.
Regolare `--frequency` sul tono e, se necessario, `--threshold` (ampiezza
normalizzata minima) per escludere il rumore. Il rilevatore Goertzel usa una
finestra di 14 ms, aggiornata ogni 4 ms (32 campioni a 8000 Hz), e soglie
distinte di attivazione e rilascio, adattate anche al rumore a larga banda.
La maggiore selettività attenua i toni lontani dalla frequenza impostata:
regolarla vicino al segnale ricevuto. La velocità viene stimata dai tempi recenti
dei segnali; impulsi troppo brevi vengono scartati. 8000 Hz è consigliato per la ricezione CW.
Durante l'acquisizione interattiva con `arecord`, usare Pagina Su e Pagina Giù
per aumentare o diminuire la frequenza del tono di 10 Hz. Con
`--status` la frequenza corrente appare nella riga di stato. I tasti richiedono
stdin, stdout e stderr sullo stesso terminale in primo piano; non sono attivi
con `--stdin` o con output reindirizzato.

Premere `Ctrl+N` per attivare o disattivare il filtro anti-fruscio; nella riga di
stato `NR: ON/OFF` indica la selezione. All'avvio è disattivato. Il filtro
riduce i falsi rilevamenti da rumore a larga banda confrontando l'energia del
tono con quella complessiva su una finestra di 8 ms prima di decidere se
decodificare un tono, per non escludere facilmente segnali leggermente
fuori frequenza. La barra
misura il livello prima di questo controllo, quindi non cambia attivando NR.
Il filtro non modifica l'audio e può escludere segnali CW molto deboli; non
elimina interferenze sulla stessa frequenza.

## Trasmissione Morse

Con acquisizione interattiva e stdin, stdout e stderr sullo stesso terminale
in primo piano, la console `TRANSMIT` in basso permette di scrivere il messaggio;
sui terminali piccoli usa il prompt compatto `TX❯`. Invio
avvia la trasmissione, Backspace cancella l'ultimo carattere; massimo 512
caratteri. Sono ammessi caratteri ASCII presenti nell'alfabeto Morse del
programma, oltre a `=`, `+` e `-`. I caratteri non supportati vengono segnalati prima dell'invio.
Le minuscole diventano maiuscole. Durante la trasmissione si può preparare
un altro messaggio, ma bisogna attendere la fine prima di premere Invio.
Le frecce su e giù richiamano i messaggi inviati nella sessione corrente;
scorrendo oltre il più recente si torna al testo che si stava scrivendo.
Le frecce sinistra e destra spostano il cursore nel testo TX.

Senza Hamlib, il tono viene riprodotto da `aplay` sul dispositivo `--output-device`, alla
frequenza corrente. La velocità segue l'ultimo WPM ricevuto; prima di
ricevere viene usato `--wpm`. Il testo trasmesso compare progressivamente
in magenta nel testo continuo. La ricezione è sospesa durante l'invio e
riparte al termine: eventuali segnali ricevuti nel frattempo vanno persi.
Con Ollama il testo ricevuto in sospeso viene completato prima della
trasmissione; il testo trasmesso non viene inviato al modello.
Questa funzione genera soltanto audio: non controlla il PTT di una radio.
Non è disponibile con `--stdin` o output reindirizzato.

### Radio con Hamlib

Installare Hamlib, inclusi `rigctld` e, facoltativamente, `rigctl`. Su
Debian/Ubuntu, gli strumenti sono disponibili nel pacchetto `libhamlib-utils`:

```console
sudo apt install libhamlib-utils
```

Per elencare i modelli disponibili:

```console
rigctl -l
```

Per usare il generatore CW della radio e leggere frequenza e S-meter, avviare
`rigctld` separatamente scegliendo modello, porta e velocità seriale. Per
esempio, per un IC-7300 (modello Hamlib 3073), in un terminale:

```console
rigctld -m 3073 -r /dev/ttyUSB0 -s 19200 -T 127.0.0.1
```

Lasciando il server avviato, in un altro terminale eseguire dalla directory
del progetto:

```console
./target/release/cwvista --rigctld 127.0.0.1:4532 --status
```

Il dispositivo e la velocità sono esempi: usare quelli configurati nella radio.
`rigctl -l` elenca i modelli Hamlib. Il server rigctld non autentica i client:
non esporlo su reti non fidate.

La barra mostra `RF` (frequenza VFO riportata dalla radio) e `Tone` (tono audio
del decoder). Dopo la frequenza, `S.` mostra lo S-meter basato su `STRENGTH` di Hamlib,
aggiornato circa ogni secondo: sotto S9 mostra un valore S approssimato a passi
di 6 dB, sopra S9 mostra i dB aggiuntivi (`+100` indica 100 dB sopra S9;
`>+999` indica oltre 999 dB). `S--` indica che la lettura non è
supportata, `S?` che non è disponibile. Quando c'è spazio, la barra accanto al
valore mostra il livello radio istantaneo, da -54 a +60 dB rispetto a S9;
trattini indicano una lettura non disponibile. Dipende dalla radio e dalla calibrazione
del backend; è distinto dal livello del tono audio. La frequenza RF usa punti per le migliaia e nasconde l'ultima
cifra degli Hz, senza arrotondare: 28049100 Hz appare come `28.049.10`.
Non calcola eventuali offset RIT/XIT o la frequenza TX in split.
Se la lettura fallisce mostra `RF ?` e segnala l'errore.

Con `--rigctld` l'invio usa `send_morse`, non `aplay`; occorrono modo CW/CWR,
full break-in e supporto Hamlib per lettura KEYSPD, invio, attesa e arresto CW.
La velocità è quella impostata sulla radio, non il WPM ricevuto; non modificarla
durante un messaggio. Il testo è accodato a blocchi di massimo 25 caratteri;
parole più lunghe possono avere una pausa nel mezzo. Il testo visualizzato
indica i caratteri accodati, non una conferma che siano già stati irradiati.
La fine di ciascun blocco è stimata dalla velocità del keyer e verificata
tramite `wait_morse`; questa stima non garantisce il completamento se i tempi
effettivi della radio differiscono. La ricezione resta sospesa durante l'invio.

L'arresto CAT su interruzione o errore è **best-effort**: se CAT o rigctld
non rispondono, la radio può continuare a trasmettere il testo già accodato.
Il comando di attesa Hamlib può ritardare l'arresto; usare i controlli fisici
della radio se necessario. Verificare modo, frequenza, collegamenti e carico
appropriato prima di abilitare la trasmissione. Questa integrazione non è
stata verificata su un IC-7300 reale.

Per inviare audio da un'altra sorgente, usare PCM grezzo mono S16_LE alla
frequenza indicata da `--rate`, ad esempio:

```console
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin
```

Con `--stdin` la fine del flusso termina il programma. WAV e altri formati
con intestazione devono essere convertiti in PCM grezzo prima dell'uso.

## Correzione facoltativa con Ollama

Installare Ollama e avviare il server locale, se non è già attivo:

```console
ollama serve
```

Con il server attivo, in un altro terminale scaricare il modello:

```console
ollama pull qwen2.5:0.5b
```

Poi, dalla directory del progetto:

```console
./target/release/cwvista --frequency 600 --status --ollama
```

Il server deve essere attivo su `127.0.0.1:11434` (avviarlo con `ollama serve`
se necessario). `--ollama-model NOME` permette di scegliere un altro modello
installato; `--ollama-port N` cambia la porta locale. Le richieste restano
locali e non usano proxy. Prima di iniziare la ricezione, cwvista verifica che
Ollama sia raggiungibile e che il modello selezionato sia installato; in caso
contrario termina con un messaggio di errore, senza scaricare il modello.

Per esempio, per usare un modello diverso, prima scaricarlo:

```console
ollama pull qwen2.5:7b
```

Poi avviare cwvista dalla directory del progetto:

```console
./target/release/cwvista --frequency 600 --status --ollama --ollama-model qwen2.5:7b
```

Sostituisci il nome in `--ollama-model` per scegliere un altro modello.
Tutte le richieste usano `temperature: 0`, `top_p: 0.1`,
`repeat_penalty: 1.2` e un contesto di 2048 token, per lasciare spazio al
prompt; per Qwen3 viene disattivata anche la modalità thinking.
I modelli più grandi richiedono più memoria e possono essere più lenti: se non
riescono a tenere il passo, la coda può riempirsi.

Il prompt di sistema si trova in `ollama-prompt.md` nella directory corrente.
Puoi modificarlo senza ricompilare: viene letto all'avvio con `--ollama`.
Per usare un file diverso o avviare da un'altra directory, specifica
`--ollama-prompt /percorso/prompt.md`. Un file mancante o vuoto causa un errore
esplicito.

Per esaminare le chiamate senza interferire con la schermata, attiva il log:

```console
./target/release/cwvista --frequency 600 --status --ollama --ollama-debug ollama-debug.log
```

In un altro terminale, dalla stessa directory:

```console
tail -f ollama-debug.log
```

Il file contiene solo il testo inviato a Ollama e il testo restituito, anche
quando la risposta viene rifiutata. Gli errori sono segnalati sul terminale.
Viene aggiornato dopo ogni stringa e aggiunto in coda se
esiste già; un nuovo file è creato con permessi riservati all'utente. Un file
esistente mantiene i suoi permessi. Il log può contenere il testo ricevuto:
proteggilo ed eliminalo quando non serve.
Errori di apertura o scrittura del log interrompono il programma.
Se Ollama restituisce una risposta incompleta o non valida, il testo originale
della finestra viene conservato, viene mostrato un avviso e la decodifica continua.

Il testo appare subito. Ollama riceve finestre sovrapposte di 25–40 caratteri:
in genere si invia una finestra intorno ai 32 caratteri, preferendo il confine
di una parola, e si conserva circa metà del testo per la finestra successiva.
Una parola senza spazi può essere spezzata al limite di 40 caratteri. Dopo due
secondi di inattività, o alla fine del flusso, si invia anche un blocco più
breve e si chiude la finestra. La porzione sovrapposta rimane in attesa e
viene corretta dalla finestra successiva prima di essere definitivamente
emessa; il testo reindirizzato può quindi essere ritardato. La sovrapposizione
offre contesto ma non garantisce la ricostruzione dei nominativi.
Un thread separato esegue le richieste senza bloccare normalmente l'audio.
Se la coda si riempie, il programma segnala il problema e termina. Se Ollama
non è raggiungibile o risponde con un errore, viene conservato il testo
originale e la richiesta successiva riprova automaticamente. Quando
stdout non è il terminale condiviso con stderr, il testo viene invece scritto
solo dopo la correzione, per consentirne il reindirizzamento.
Sul terminale i blocchi in attesa di correzione sono giallo chiaro; dopo la
risposta, le parole modificate o aggiunte diventano ciano brillante e quelle
invariate tornano al colore normale. L'output reindirizzato non contiene codici
colore.

Il punto `AI` diventa verde durante una richiesta e torna grigio quando
termina. Se Ollama non è raggiungibile, restituisce un errore oppure una
risposta incompleta o non valida, diventa rosso fino alla richiesta successiva;
il testo originale viene conservato. Con stdout
reindirizzato, `--status` scrive `AI: elaborazione` su stderr a ogni richiesta.

Il modello può modificare erroneamente parole, nominativi e numeri: verificare
il risultato, specialmente per i dati radio importanti. Il prompt descrive i
messaggi CW radioamatoriali e chiede di conservare nominativi, rapporti e
abbreviazioni come CQ, RST, QTH, QSO e 73, senza espanderle. Il primo utilizzo può
richiedere più tempo per caricare il modello. Il prompt chiede inoltre di
convertire il rapporto abbreviato CW `5NN` in `599`.

## Architettura

Il programma usa thread e canali per separare acquisizione, decodifica,
visualizzazione e operazioni potenzialmente lente:

1. **Acquisizione e decoder** — `src/main.rs` avvia `arecord` oppure legge
   PCM da stdin; `src/decoder.rs` rileva il tono con Goertzel, soglie adattive
   e filtro anti-fruscio opzionale. Il decoder interpreta impulsi e pause,
   stima i WPM e invia i caratteri decodificati alla coda di output.
2. **Livello e interfaccia** — un thread separato riceve le misure del tono e
   aggiorna livello, picco e storico. `src/terminal.rs` gestisce la schermata,
   il testo RX/TX, gli indicatori e la console di trasmissione; senza terminale
   condiviso il testo viene emesso su stdout senza interfaccia grafica.
3. **Correzione opzionale** — `src/correction.rs` invia finestre di testo al
   server Ollama locale tramite un worker separato. Le risposte vengono
   validate e riallineate alle porzioni ricevute; quelle incomplete o non
   valide lasciano il testo originale.
4. **Nominativi opzionali** — `src/callsign.rs` scarica e mantiene la cache
   CTY in un thread separato; la schermata usa il database per riconoscere e
   mostrare i nominativi ricevuti.
5. **Comandi e trasmissione** — `src/tuning.rs` gestisce tastiera e cronologia;
   `src/transmit.rs` genera il Morse audio. Con Hamlib, `src/rig.rs` comunica
   con `rigctld` via TCP per frequenza, S-meter e keyer della radio. Durante
   il TX la decodifica RX viene sospesa.

Alcune code sono limitate: se Ollama non riesce a tenere il passo e la sua coda
si riempie, il programma segnala l'errore e si arresta.

## Test

```console
cargo test
```

Se i componenti Rust `rustfmt` e `clippy` sono installati, si possono eseguire
anche:

```console
cargo fmt --check
```

```console
cargo clippy --all-targets -- -D warnings
```

## Licenza

[MIT](LICENSE).

# cwvista per Linux

Decoder Morse in tempo reale derivato da cWizard. Un thread acquisisce l'audio,
applica Goertzel, soglia adattiva e noise blanker e decodifica i tempi; altri
due thread consumano separatamente le code dei caratteri e del livello.
La velocita si adatta ai segnali ricevuti; `--wpm` imposta la stima iniziale.
Sequenze Morse non riconosciute sono visualizzate come `?`.

## Requisiti e avvio

Servono Rust/Cargo e, per l'acquisizione e la trasmissione, `arecord` e `aplay` (pacchetto
`alsa-utils`). Cargo scarica le dipendenze Rust necessarie alla compilazione.

```sh
cd /home/corrado/programming/cwvista
cargo build --release
./target/release/cwvista --frequency 600 --status
```

Il dispositivo ALSA predefinito deve essere configurato per acquisire il
microfono o l'ingresso audio desiderato. Per elencare i dispositivi:
`arecord -L`; per sceglierne uno: `--device NOME`. Il testo va su stdout;
`--status` mostra la barra del livello e i WPM stimati sopra il testo continuo
quando stdout e stderr condividono il terminale. La schermata mostra la parte
piu recente del testo e va a capo dopo due secondi di silenzio audio. Il ritorno
a capo e solo visivo e non viene aggiunto all'output reindirizzato. Per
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
| `--wpm N` | Stima iniziale della velocita, da 5 a 60 WPM | `20` |
| `--rigctld IP:PORTA` | Abilita radio Hamlib tramite server rigctld | disattivato |
| `--status` | Mostra frequenza, filtro, livello e WPM | disattivato |
| `--callsigns` | Evidenzia nominativi plausibili e mostra dati DXCC | disattivato |
| `--mycallsign CALL` | Esclude il proprio nominativo dalla lista CTY | non impostato |
| `--ollama` | Abilita la correzione locale | disattivato |
| `--ollama-model NOME` | Modello Ollama installato | `qwen2.5:0.5b` |
| `--ollama-port N` | Porta locale Ollama, da 1 a 65535 | `11434` |
| `--ollama-prompt FILE` | File del prompt di sistema | `./ollama-prompt.md` |
| `--ollama-debug FILE` | Aggiunge richieste e risposte al log; richiede `--ollama` | disattivato |

### Esempi di avvio

```sh
# Aiuto e ricezione con stato
./target/release/cwvista --help
./target/release/cwvista --status
./target/release/cwvista --status --callsigns
./target/release/cwvista --status --callsigns --mycallsign IZ1ABC

# Dispositivo, frequenza, soglia e velocita iniziale
./target/release/cwvista --device hw:1,0 --frequency 700 --threshold 0.02 --wpm 25 --status
./target/release/cwvista --device hw:1,0 --output-device hw:2,0 --status

# Frequenza di campionamento diversa
./target/release/cwvista --rate 48000 --frequency 700 --status

# Audio PCM da stdin e testo salvato su file
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin --rate 8000 --status > ricevuto.txt

# Correzione con modello, porta, prompt e log scelti
./target/release/cwvista --status --ollama --ollama-model qwen3:8b --ollama-port 11434 --ollama-prompt ./ollama-prompt.md --ollama-debug ollama-debug.log
```

Il nome ALSA `hw:1,0` e solo un esempio: verificare i dispositivi con `arecord -L`.

## Riconoscimento dei nominativi

Con `--callsigns` occorrono `curl` e una connessione Internet almeno al primo
utilizzo. Un thread separato scarica il database pubblico
[CTY di country-files.com](https://www.country-files.com/cty/cty_wt_mod.dat)
e lo salva in `${XDG_CACHE_HOME:-$HOME/.cache}/cwcli/cty_wt_mod.dat`.
Il nome `cwcli` della cache e mantenuto per compatibilita con la versione precedente.
La cache viene controllata ogni giorno e aggiornata quando ha almeno sette
giorni; se il download fallisce, viene mantenuta la cache valida precedente e
la schermata segnala l'errore (`CTY!` se usa la cache). Il download non
blocca la decodifica.

Su un terminale condiviso da stdout e stderr, tre righe sotto lo stato mostrano
i tre nominativi distinti piu recenti, con il piu recente in basso, con entita DXCC,
continente, zone CQ e ITU, coordinate e scostamento UTC indicativi. Una riga
separa i nominativi dal testo RX/TX. Nei terminali molto piccoli lo spazio dei
nominativi si riduce e il separatore viene omesso se necessario, per conservare
una riga di testo. Le coordinate usano longitudine
positiva verso est. Si tratta dei dati associati al prefisso, non
necessariamente della posizione effettiva della stazione; UTC non considera
automaticamente l'ora legale. I prefissi portatili e le eccezioni esatte CTY
vengono riconosciuti; `/MM` e `/AM` non vengono attribuiti a una nazione.
Una nuova occorrenza di un nominativo gia visto lo riporta nella riga in basso.
Nelle righe CTY i nominativi sono evidenziati in verde e i dettagli restano
chiari; eventuali errori CTY sono evidenziati in rosso.
La lista contiene solo i nominativi ricevuti, non quelli trasmessi.
Con `--mycallsign` si indica il proprio nominativo base: viene escluso dal
riconoscimento CTY, anche con prefissi o suffissi portatili separati da `/`,
ma rimane nel testo ricevuto o trasmesso e appare nella barra di stato.
L'opzione non attiva `--callsigns`.

Un nominativo completo e plausibile con prefisso noto appare verde; l'ultima
parola viene considerata completa dopo due secondi di inattivita o a fine
input. Con Ollama rimane gialla finche e in attesa, poi diventa verde se
riconosciuta, anche se corretta. Il controllo verifica forma e prefisso:
**non dimostra che il nominativo sia assegnato o attivo** e puo produrre falsi
positivi. Senza terminale condiviso il riconoscimento viene disattivato con
un avviso su stderr e stdout resta testo semplice.

La barra nello stato rappresenta il livello del tono selezionato su scala
logaritmica da -60 a 0 dB rispetto all'ampiezza normalizzata. Il simbolo `┃`
magenta mantiene visibile il picco per due secondi, sullo stesso sfondo grigio
uniforme della barra. La barra e disponibile sul terminale condiviso e scende
gradualmente a 30 dB al secondo, mentre risponde subito agli aumenti. Il
decadimento riguarda solo la visualizzazione, non la decodifica;
lo stato reindirizzato rimane testuale. Sui terminali piu
ampi la riga di stato evidenzia frequenza, filtro e WPM, e colora la barra
dal verde al giallo e al rosso; sui terminali stretti usa una versione compatta.
Quando c'e spazio, sotto lo stato il grafico compatto `SIGNAL` mostra rettangoli
affiancati per il livello medio del tono nel tempo, con campioni di circa 100 ms
e fino a 6,4 secondi di storia. Il livello corrente e il picco sono mostrati
prima dello storico. La scala e logaritmica come la barra; gli intervalli tra
campioni vengono interpolati e non mostrano quindi l'andamento reale durante
eventuali interruzioni. Nei terminali piccoli il grafico viene nascosto.
Il punto accanto a `SIGNAL` e verde quando il decoder rileva un tono CW
durante l'ultimo aggiornamento, rosso in trasmissione e grigio altrimenti.
Su terminali sufficientemente larghi, `AI` indica lo stato Ollama
(grigio in attesa, ciano attivo, verde risposta
valida, rosso avviso); la lampadina mantiene il comportamento precedente.

La frequenza iniziale e 600 Hz, la frequenza di campionamento e 8000 Hz.
Regolare `--frequency` sul tono e, se necessario, `--threshold` (ampiezza
normalizzata minima) per escludere il rumore. Il rilevatore Goertzel usa una
finestra di 14 ms, aggiornata ogni 4 ms (32 campioni a 8000 Hz), e soglie
distinte di attivazione e rilascio, adattate anche al rumore a larga banda.
La maggiore selettivita attenua i toni lontani dalla frequenza impostata:
regolarla vicino al segnale ricevuto. La velocita viene stimata dai tempi recenti
dei segnali; impulsi troppo brevi vengono scartati. 8000 Hz e consigliato per la ricezione CW.
Durante l'acquisizione interattiva con `arecord`, usare Pagina Su e Pagina Giu
per aumentare o diminuire la frequenza del tono di 10 Hz. Con
`--status` la frequenza corrente appare nella riga di stato. I tasti richiedono
stdin, stdout e stderr sullo stesso terminale in primo piano; non sono attivi
con `--stdin` o con output reindirizzato.

Premere `Ctrl+N` per attivare o disattivare il filtro anti-fruscio; nella riga di
stato `NR: ON/OFF` indica la selezione. All'avvio e disattivato. Il filtro
riduce i falsi rilevamenti da rumore a larga banda confrontando l'energia del
tono con quella complessiva su una finestra di 8 ms prima di decidere se
decodificare un tono, per non escludere facilmente segnali leggermente
fuori frequenza. La barra
misura il livello prima di questo controllo, quindi non cambia attivando NR.
Il filtro non modifica l'audio e puo escludere segnali CW molto deboli; non
elimina interferenze sulla stessa frequenza.

## Trasmissione Morse

Con acquisizione interattiva e stdin, stdout e stderr sullo stesso terminale
in primo piano, la console `TRANSMIT` in basso permette di scrivere il messaggio;
sui terminali piccoli usa il prompt compatto `TX❯`. Invio
avvia la trasmissione, Backspace cancella l'ultimo carattere; massimo 512
caratteri. Sono ammessi caratteri ASCII presenti nell'alfabeto Morse del
programma, oltre a `=`, `+` e `-`. I caratteri non supportati vengono segnalati prima dell'invio.
Le minuscole diventano maiuscole. Durante la trasmissione si puo preparare
un altro messaggio, ma bisogna attendere la fine prima di premere Invio.
Le frecce su e giu richiamano i messaggi inviati nella sessione corrente;
scorrendo oltre il piu recente si torna al testo che si stava scrivendo.
Le frecce sinistra e destra spostano il cursore nel testo TX.

Senza Hamlib, il tono viene riprodotto da `aplay` sul dispositivo `--output-device`, alla
frequenza corrente. La velocita segue l'ultimo WPM ricevuto; prima di
ricevere viene usato `--wpm`. Il testo trasmesso compare progressivamente
in magenta nel testo continuo. La ricezione e sospesa durante l'invio e
riparte al termine: eventuali segnali ricevuti nel frattempo vanno persi.
Con Ollama il testo ricevuto in sospeso viene completato prima della
trasmissione; il testo trasmesso non viene inviato al modello.
Questa funzione genera soltanto audio: non controlla il PTT di una radio.
Non e disponibile con `--stdin` o output reindirizzato.

### Radio con Hamlib

Per usare il generatore CW della radio e leggere la frequenza del VFO, avviare
`rigctld` separatamente scegliendo modello, porta e velocita seriale. Per
esempio, per un IC-7300 (modello Hamlib 3073):

```sh
rigctld -m 3073 -r /dev/ttyUSB0 -s 19200 -T 127.0.0.1
# In un altro terminale:
./target/release/cwvista --rigctld 127.0.0.1:4532 --status
```

Il dispositivo e la velocita sono esempi: usare quelli configurati nella radio.
`rigctl -l` elenca i modelli Hamlib. Il server rigctld non autentica i client:
non esporlo su reti non fidate.

La barra mostra `RF` (frequenza VFO riportata dalla radio) e `Tone` (tono audio
del decoder). Dopo la frequenza, lo S-meter usa `STRENGTH` di Hamlib,
aggiornato circa ogni secondo: sotto S9 mostra un valore S approssimato a passi
di 6 dB, sopra S9 mostra i dB aggiuntivi. `S--` indica che la lettura non e
supportata, `S?` che non e disponibile. Dipende dalla radio e dalla calibrazione
del backend; e distinto dal livello del tono audio. La frequenza RF usa punti per le migliaia e nasconde l'ultima
cifra degli Hz, senza arrotondare: 28049100 Hz appare come `28.049.10`.
Non calcola eventuali offset RIT/XIT o la frequenza TX in split.
Se la lettura fallisce mostra `RF ?` e segnala l'errore.

Con `--rigctld` l'invio usa `send_morse`, non `aplay`; occorrono modo CW/CWR,
full break-in e supporto Hamlib per lettura KEYSPD, invio, attesa e arresto CW.
La velocita e quella impostata sulla radio, non il WPM ricevuto; non modificarla
durante un messaggio. Il testo e accodato a blocchi di massimo 25 caratteri;
parole piu lunghe possono avere una pausa nel mezzo. Il testo visualizzato
indica i caratteri accodati, non una conferma che siano gia stati irradiati.
La fine di ciascun blocco e stimata dalla velocita del keyer e verificata
tramite `wait_morse`; questa stima non garantisce il completamento se i tempi
effettivi della radio differiscono. La ricezione resta sospesa durante l'invio.

L'arresto CAT su interruzione o errore e **best-effort**: se CAT o rigctld
non rispondono, la radio puo continuare a trasmettere il testo gia accodato.
Il comando di attesa Hamlib puo ritardare l'arresto; usare i controlli fisici
della radio se necessario. Verificare modo, frequenza, collegamenti e carico
appropriato prima di abilitare la trasmissione. Questa integrazione non e
stata verificata su un IC-7300 reale.

Per inviare audio da un'altra sorgente, usare PCM grezzo mono S16_LE alla
frequenza indicata da `--rate`, ad esempio:

```sh
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin
```

Con `--stdin` la fine del flusso termina il programma. WAV e altri formati
con intestazione devono essere convertiti in PCM grezzo prima dell'uso.

## Correzione facoltativa con Ollama

Installare e avviare Ollama localmente, quindi scaricare il modello:

```sh
ollama pull qwen2.5:0.5b
./target/release/cwvista --frequency 600 --status --ollama
```

Il server deve essere attivo su `127.0.0.1:11434` (avviarlo con `ollama serve`
se necessario). `--ollama-model NOME` permette di scegliere un altro modello
installato; `--ollama-port N` cambia la porta locale. Le richieste restano
locali e non usano proxy. Prima di iniziare la ricezione, cwvista verifica che
Ollama sia raggiungibile e che il modello selezionato sia installato; in caso
contrario termina con un messaggio di errore, senza scaricare il modello.

Per esempio, scegli uno dei seguenti modelli e scaricalo prima dell'uso:

```sh
ollama pull qwen2.5:3b
# Oppure: ollama pull qwen2.5:7b
# Oppure: ollama pull qwen3:8b
./target/release/cwvista --frequency 600 --status --ollama --ollama-model qwen2.5:3b
```

Sostituisci il nome in `--ollama-model` per scegliere un altro modello.
Tutte le richieste usano `temperature: 0`, `top_p: 0.1`,
`repeat_penalty: 1.2` e un contesto di 2048 token, per lasciare spazio al
prompt; per Qwen3 viene disattivata anche la modalita thinking.
I modelli piu grandi richiedono piu memoria e possono essere piu lenti: se non
riescono a tenere il passo, la coda puo riempirsi.

Il prompt di sistema si trova in `ollama-prompt.md` nella directory corrente.
Puoi modificarlo senza ricompilare: viene letto all'avvio con `--ollama`.
Per usare un file diverso o avviare da un'altra directory, specifica
`--ollama-prompt /percorso/prompt.md`. Un file mancante o vuoto causa un errore
esplicito.

Per esaminare le chiamate senza interferire con la schermata, attiva il log:

```sh
./target/release/cwvista --frequency 600 --status --ollama --ollama-debug ollama-debug.log
```

In un altro terminale, esegui `tail -f ollama-debug.log` dalla stessa directory.
Il file contiene solo il testo inviato a Ollama e il testo restituito, anche
quando la risposta viene rifiutata. Gli errori sono segnalati sul terminale.
Viene aggiornato dopo ogni stringa e aggiunto in coda se
esiste gia; un nuovo file e creato con permessi riservati all'utente. Un file
esistente mantiene i suoi permessi. Il log puo contenere il testo ricevuto:
proteggilo ed eliminalo quando non serve.
Errori di apertura o scrittura del log interrompono il programma.
Se Ollama restituisce una risposta incompleta o non valida, il testo originale
della finestra viene conservato, viene mostrato un avviso e la decodifica continua.

Il testo appare subito. Ollama riceve finestre sovrapposte di 25–40 caratteri:
in genere si invia una finestra intorno ai 32 caratteri, preferendo il confine
di una parola, e si conserva circa meta del testo per la finestra successiva.
Una parola senza spazi puo essere spezzata al limite di 40 caratteri. Dopo due
secondi di inattivita, o alla fine del flusso, si invia anche un blocco piu
breve e si chiude la finestra. La porzione sovrapposta rimane in attesa e
viene corretta dalla finestra successiva prima di essere definitivamente
emessa; il testo reindirizzato puo quindi essere ritardato. La sovrapposizione
offre contesto ma non garantisce la ricostruzione dei nominativi.
Un thread separato esegue le richieste senza bloccare normalmente l'audio.
Se la coda si riempie o Ollama
risponde con un errore, il programma segnala il problema e termina. Quando
stdout non e il terminale condiviso con stderr, il testo viene invece scritto
solo dopo la correzione, per consentirne il reindirizzamento.
Sul terminale i blocchi in attesa di correzione sono giallo chiaro; dopo la
risposta, le parole modificate o aggiunte diventano ciano brillante e quelle
invariate tornano al colore normale. L'output reindirizzato non contiene codici
colore.

Durante una richiesta a Ollama compare 💡 all'inizio della riga di stato; resta
visibile per due secondi dopo la risposta. Con stdout reindirizzato, `--status`
scrive 💡 su stderr a ogni richiesta.
Se la risposta e incompleta o non valida, la lampadina appare su sfondo rosso
fino alla richiesta successiva; il testo originale viene conservato.

Il modello puo modificare erroneamente parole, nominativi e numeri: verificare
il risultato, specialmente per i dati radio importanti. Il prompt descrive i
messaggi CW radioamatoriali e chiede di conservare nominativi, rapporti e
abbreviazioni come CQ, RST, QTH, QSO e 73, senza espanderle. Il primo utilizzo puo
richiedere piu tempo per caricare il modello. Il prompt chiede inoltre di
convertire il rapporto abbreviato CW `5NN` in `599`.

## Test

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

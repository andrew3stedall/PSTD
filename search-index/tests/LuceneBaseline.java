// Local benchmark baseline for one exact subject term, scope and newest-first cards.
import java.io.*;
import java.net.*;
import java.nio.channels.*;
import java.nio.file.*;
import java.util.StringJoiner;
import org.apache.lucene.analysis.standard.StandardAnalyzer;
import org.apache.lucene.document.*;
import org.apache.lucene.index.*;
import org.apache.lucene.search.*;
import org.apache.lucene.store.NIOFSDirectory;

class LuceneBaseline {
    static final Sort SORT = new Sort(new SortField("sent", SortField.Type.LONG, true),
                                      new SortField("key", SortField.Type.STRING));
    static final Query QUERY = new BooleanQuery.Builder()
        .add(new TermQuery(new Term("scope", "t1")), BooleanClause.Occur.FILTER)
        .add(new TermQuery(new Term("subject", "benchmark")), BooleanClause.Occur.FILTER).build();

    static void build(Path path, int count) throws IOException {
        try (var directory = new NIOFSDirectory(path);
             var writer = new IndexWriter(directory, new IndexWriterConfig(new StandardAnalyzer()))) {
            for (int i = 0; i < count; i++) {
                var doc = new Document();
                var key = "k" + i;
                doc.add(new StoredField("key", key));
                doc.add(new StoredField("rev", "r1"));
                doc.add(new StringField("scope", i % 5 == 0 ? "t2" : "t1", Field.Store.YES));
                doc.add(new TextField("subject", i % 3 == 0 ? "benchmark" : "other", Field.Store.YES));
                doc.add(new NumericDocValuesField("sent", i));
                doc.add(new StoredField("sent_us", i));
                doc.add(new SortedDocValuesField("key", new org.apache.lucene.util.BytesRef(key)));
                writer.addDocument(doc);
            }
        }
    }

    final Path state;
    final java.util.Map<String, IndexSearcher> generations = new java.util.HashMap<>();
    LuceneBaseline(Path state) { this.state = state; }

    synchronized IndexSearcher current() throws IOException {
        var name = Files.readString(state.resolve("current")).strip();
        var searcher = generations.get(name);
        if (searcher == null) {
            searcher = new IndexSearcher(DirectoryReader.open(new NIOFSDirectory(state.resolve(name))));
            generations.put(name, searcher);
        }
        return searcher;
    }

    void handle(SocketChannel channel) {
        try (channel;
             var in = new BufferedReader(Channels.newReader(channel, java.nio.charset.StandardCharsets.UTF_8));
             var out = new BufferedWriter(Channels.newWriter(channel, java.nio.charset.StandardCharsets.UTF_8))) {
            while (in.readLine() != null) {
                var searcher = current();
                var stored = searcher.storedFields();
                var response = new StringJoiner(",", "{\"page\":{\"hits\":[", "]}}\n");
                for (var hit : searcher.search(QUERY, 10, SORT).scoreDocs) {
                    var doc = stored.document(hit.doc);
                    response.add("{\"key\":\"" + doc.get("key") + "\",\"scope\":\"" + doc.get("scope")
                        + "\",\"rev\":\"" + doc.get("rev") + "\",\"subject\":\"" + doc.get("subject")
                        + "\",\"sent_us\":" + doc.get("sent_us") + "}");
                }
                out.write(response.toString());
                out.flush();
            }
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    public static void main(String[] args) throws IOException {
        var path = Path.of(args[1]);
        if (args[0].equals("build")) {
            build(path, Integer.parseInt(args[2]));
            return;
        }
        var baseline = new LuceneBaseline(path);
        try (var listener = ServerSocketChannel.open(StandardProtocolFamily.UNIX)) {
            listener.bind(UnixDomainSocketAddress.of(args[2]), 384);
            while (true) {
                var client = listener.accept();
                Thread.ofPlatform().start(() -> baseline.handle(client));
            }
        }
    }
}
